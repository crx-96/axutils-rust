//! Governor 限流状态请求驱动无锁清理调度（启用 `governor` feature 后可用）。
//!
//! 清理策略具备两项核心护栏：
//! - **非阻塞与防重叠**：请求热路径仅执行原子检查与 CAS 占位，真正扫描通过
//!   `axutils_rt::spawn_blocking` 在阻塞线程池执行，前一次未结束绝不重叠投递；
//! - **低频条件收缩**：仅当淘汰后条目数低于历史峰值容量水位的 `1/4`
//!   （`len < capacity_watermark / 4` 且水位 `>= 64`）时执行 `shrink_to_fit()`。

mod scheduler;

use std::{
    fmt,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use tokio::task::AbortHandle;
use tower::{Layer, Service};

use self::scheduler::CleanupState;

pub(crate) use self::scheduler::{
    DEFAULT_CLEANUP_INTERVAL, should_shrink, validate_cleanup_interval,
};

/// 构造配对的请求驱动清理 Layer 与生命周期停止句柄。
pub(crate) fn build_cleanup_pair(
    interval: Duration,
    cleanup: Arc<dyn Fn() + Send + Sync>,
) -> (GovernorCleanupLayer, GovernorCleanupHandle) {
    let closed = Arc::new(AtomicBool::new(false));
    let task = Arc::new(Mutex::new(None));
    let state = Arc::new(CleanupState::new(
        interval,
        Arc::clone(&closed),
        Arc::clone(&task),
        cleanup,
    ));
    let layer = GovernorCleanupLayer { state };
    let handle = GovernorCleanupHandle { closed, task };
    (layer, handle)
}

/// 请求驱动的 Governor 限流状态后台清理 [`Layer`]。
///
/// 每次请求仅在热路径执行无锁原子时间/在途检查；到期且无在途扫描时，通过
/// `axutils_rt::spawn_blocking` 异步执行 `retain_recent()` 与峰值 1/4 条件收缩，不阻塞 HTTP 请求。
/// 需与配对的 [`GovernorCleanupHandle`] 配合使用（可托管给
/// [`crate::AxumServerBuilder::with_governor_cleanup_handle`] 随服务停机自动停止）。
#[derive(Clone)]
pub struct GovernorCleanupLayer {
    /// 全部克隆实例共享的无锁调度状态。
    state: Arc<CleanupState>,
}

impl GovernorCleanupLayer {
    /// 返回配置的最小清理间隔。
    #[must_use]
    pub fn cleanup_interval(&self) -> Duration {
        Duration::from_millis(self.state.interval_ms())
    }

    /// 返回关联的清理句柄是否已触发停止。
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.state.is_closed()
    }
}

impl fmt::Debug for GovernorCleanupLayer {
    /// 仅输出调度间隔与停机状态，不暴露限流器内部条目。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GovernorCleanupLayer")
            .field("interval_ms", &self.state.interval_ms())
            .field("stopped", &self.is_stopped())
            .finish_non_exhaustive()
    }
}

impl<S> Layer<S> for GovernorCleanupLayer {
    type Service = GovernorCleanupService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        GovernorCleanupService {
            inner,
            state: Arc::clone(&self.state),
        }
    }
}

/// [`GovernorCleanupLayer`] 包装后的实际 Tower 服务实现。
#[derive(Clone)]
pub struct GovernorCleanupService<S> {
    /// 被包装的内层服务。
    inner: S,
    /// 共享的无锁清理调度状态。
    state: Arc<CleanupState>,
}

impl<S> fmt::Debug for GovernorCleanupService<S>
where
    S: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GovernorCleanupService")
            .field("inner", &self.inner)
            .field("interval_ms", &self.state.interval_ms())
            .field("stopped", &self.state.is_closed())
            .finish_non_exhaustive()
    }
}

impl<S, Req> Service<Req> for GovernorCleanupService<S>
where
    S: Service<Req>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Req) -> Self::Future {
        self.state.schedule_if_due();
        self.inner.call(request)
    }
}

/// [`GovernorCleanupLayer`] 的生命周期控制句柄。
///
/// 调用 [`Self::stop`] 或句柄被 `Drop` 时，会立即阻止后续请求调度新的清理任务，并取消
/// 尚未开始的阻塞扫描任务（已经开始的有界扫描会运行至结束）。可传给
/// [`crate::AxumServerBuilder::with_governor_cleanup_handle`] 随服务优雅停机自动停止。
pub struct GovernorCleanupHandle {
    /// 共享停机标记。
    closed: Arc<AtomicBool>,
    /// 当前尚未完成阻塞任务的取消句柄槽。
    task: Arc<Mutex<Option<AbortHandle>>>,
}

impl GovernorCleanupHandle {
    /// 幂等停止后续清理调度，并尝试取消尚未开始的阻塞扫描任务。
    pub fn stop(&self) {
        self.closed.store(true, Ordering::Release);
        if let Some(task) = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            task.abort();
        }
    }

    /// 返回清理器是否已处于停止状态。
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

impl Drop for GovernorCleanupHandle {
    /// 析构时自动停止清理调度并取消未开始的阻塞扫描任务。
    fn drop(&mut self) {
        self.stop();
    }
}

impl fmt::Debug for GovernorCleanupHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GovernorCleanupHandle")
            .field("stopped", &self.is_stopped())
            .finish_non_exhaustive()
    }
}
