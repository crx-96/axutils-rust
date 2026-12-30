//! Governor 限流状态请求驱动无锁清理调度（启用 `governor` feature 后可用）。
//!
//! 清理策略具备两项核心护栏：
//! - **非阻塞与防重叠**：请求热路径仅执行原子检查与 CAS 占位，真正扫描通过
//!   `axutils_rt::spawn_blocking` 在阻塞线程池执行，前一次未结束绝不重叠投递；
//! - **低频条件收缩**：仅当淘汰后条目数低于历史峰值容量水位的 `1/4`
//!   （`len < capacity_watermark / 4` 且水位 `>= 64`）时执行 `shrink_to_fit()`。

use std::{
    fmt,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use tokio::task::AbortHandle;
use tower::{Layer, Service};

use crate::error::AxumError;

/// 触发条件收缩的最小峰值水位阈值，避免极小表频繁缩容。
const MIN_SHRINK_WATERMARK: usize = 64;

/// 默认定期清理 stale key 的时间间隔（60 秒）。
pub(crate) const DEFAULT_CLEANUP_INTERVAL: Duration = Duration::from_secs(60);

/// 允许配置的最小清理间隔（1 毫秒）。
const MIN_CLEANUP_INTERVAL: Duration = Duration::from_millis(1);

/// 允许配置的最大清理间隔（1 小时）。
const MAX_CLEANUP_INTERVAL: Duration = Duration::from_secs(3600);

/// 判断清理后的条目数是否低于峰值容量水位的 `1/4`，满足条件才执行 `shrink_to_fit()`。
pub(crate) const fn should_shrink(current_len: usize, capacity_watermark: usize) -> bool {
    capacity_watermark >= MIN_SHRINK_WATERMARK && current_len < capacity_watermark / 4
}

/// 校验清理间隔边界（`1ms..=3600s`）。
pub(crate) fn validate_cleanup_interval(interval: Duration) -> Result<(), AxumError> {
    if !(MIN_CLEANUP_INTERVAL..=MAX_CLEANUP_INTERVAL).contains(&interval) {
        return Err(AxumError::InvalidConfig {
            field: "governor_cleanup_interval",
        });
    }
    Ok(())
}

/// 请求驱动的无锁 Governor 后台清理共享状态。
struct CleanupState {
    /// 调度器构造时刻，用作相对单调毫秒时钟基准。
    origin: Instant,
    /// 两次清理投递之间的最短毫秒间隔（至少 1 毫秒）。
    interval_ms: u64,
    /// 上次成功调度相对 `origin` 的毫秒数；初始为 0，满间隔后触发首次清理。
    last_started_ms: AtomicU64,
    /// 观察任务与阻塞任务共同持有的在途闩锁，防止并发扫描重叠。
    running: Arc<AtomicBool>,
    /// 停机标记；置为 `true` 后阻止后续调度并放弃未开始的清理。
    closed: Arc<AtomicBool>,
    /// 当前阻塞任务的取消句柄；仅对尚未开始执行的任务生效。
    task: Arc<Mutex<Option<AbortHandle>>>,
    /// 绑定限流器实例的有界同步清理闭包（含峰值 1/4 条件收缩）。
    cleanup: Arc<dyn Fn() + Send + Sync>,
}

impl CleanupState {
    /// 到期且无在途清理时无锁投递单次后台清理；请求热路径零锁竞争、不等待扫描完成。
    fn schedule_if_due(&self) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let elapsed_ms = u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX);
        // 热路径只做原子读；间隔未到或已有在途清理时直接返回。
        let previous = self.last_started_ms.load(Ordering::Acquire);
        if elapsed_ms.saturating_sub(previous) < self.interval_ms
            || self.running.load(Ordering::Acquire)
        {
            return;
        }
        // 通过 CAS 原子占用在途名额，保证并发请求至多只有一方进入投递分支。
        if self
            .running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let permit = Arc::new(CleanupPermit(Arc::clone(&self.running)));
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        // 拿到在途名额后再次确认间隔，防止并发线程在上一轮刚释放后重复推进时刻。
        let previous = self.last_started_ms.load(Ordering::Acquire);
        if elapsed_ms.saturating_sub(previous) < self.interval_ms {
            return;
        }
        self.last_started_ms.store(elapsed_ms, Ordering::Release);

        let cleanup = Arc::clone(&self.cleanup);
        let closed = Arc::clone(&self.closed);
        let task_slot = Arc::clone(&self.task);
        // 观察任务与阻塞任务共同持有 permit，确保前一轮扫描与句柄清理全部结束后才放行下一轮。
        if axutils_rt::spawn(async move {
            if closed.load(Ordering::Acquire) {
                return;
            }
            let blocking_closed = Arc::clone(&closed);
            let blocking_permit = Arc::clone(&permit);
            let _observer_permit = permit;
            let blocking = axutils_rt::spawn_blocking(move || {
                let _permit = blocking_permit;
                if !blocking_closed.load(Ordering::Acquire) {
                    cleanup();
                }
            });
            match blocking {
                Ok(join_handle) => {
                    {
                        let mut slot = task_slot.lock().unwrap_or_else(PoisonError::into_inner);
                        if closed.load(Ordering::Acquire) {
                            join_handle.abort();
                        } else {
                            *slot = Some(join_handle.abort_handle());
                        }
                    }
                    if let Err(error) = join_handle.await {
                        #[cfg(feature = "tracing")]
                        if !(closed.load(Ordering::Acquire) && error.is_cancelled()) {
                            let error_category = if error.is_panic() {
                                "task_panicked"
                            } else {
                                "task_cancelled"
                            };
                            tracing::error!(
                                target: "axutils::axum",
                                error_category,
                                "governor background cleanup failed"
                            );
                        }
                        #[cfg(not(feature = "tracing"))]
                        let _ = error;
                    }
                    task_slot
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take();
                }
                Err(_) => {
                    #[cfg(feature = "tracing")]
                    tracing::error!(
                        target: "axutils::axum",
                        error_category = "runtime_unavailable",
                        "governor background cleanup could not start"
                    );
                }
            }
        })
        .is_err()
        {
            // 不在 Tokio runtime 内导致 spawn 失败时回滚上次调度时刻，避免空等完整清理周期。
            self.last_started_ms.store(previous, Ordering::Release);
            #[cfg(feature = "tracing")]
            tracing::error!(
                target: "axutils::axum",
                error_category = "runtime_unavailable",
                "governor background cleanup could not be scheduled"
            );
        }
    }
}

/// 正常结束、任务取消或清理 panic 时都原子释放在途标记，避免清理永久卡死。
struct CleanupPermit(Arc<AtomicBool>);

impl Drop for CleanupPermit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// 构造配对的请求驱动清理 Layer 与生命周期停止句柄。
pub(crate) fn build_cleanup_pair(
    interval: Duration,
    cleanup: Arc<dyn Fn() + Send + Sync>,
) -> (GovernorCleanupLayer, GovernorCleanupHandle) {
    let interval_ms = u64::try_from(interval.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let closed = Arc::new(AtomicBool::new(false));
    let task = Arc::new(Mutex::new(None));
    let state = Arc::new(CleanupState {
        origin: Instant::now(),
        interval_ms,
        last_started_ms: AtomicU64::new(0),
        running: Arc::new(AtomicBool::new(false)),
        closed: Arc::clone(&closed),
        task: Arc::clone(&task),
        cleanup,
    });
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
        Duration::from_millis(self.state.interval_ms)
    }

    /// 返回关联的清理句柄是否已触发停止。
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.state.closed.load(Ordering::Acquire)
    }
}

impl fmt::Debug for GovernorCleanupLayer {
    /// 仅输出调度间隔与停机状态，不暴露限流器内部条目。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GovernorCleanupLayer")
            .field("interval_ms", &self.state.interval_ms)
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
            .field("interval_ms", &self.state.interval_ms)
            .field("stopped", &self.state.closed.load(Ordering::Acquire))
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

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc, Condvar, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use tokio::time;

    use super::{build_cleanup_pair, should_shrink, validate_cleanup_interval};
    use crate::error::AxumError;

    #[test]
    fn conditional_shrink_and_interval_bounds() {
        assert!(!should_shrink(0, 63));
        assert!(!should_shrink(16, 64));
        assert!(should_shrink(15, 64));
        assert!(!should_shrink(250, 1000));
        assert!(should_shrink(249, 1000));
        let expected = AxumError::InvalidConfig {
            field: "governor_cleanup_interval",
        };
        assert_eq!(
            validate_cleanup_interval(Duration::ZERO),
            Err(expected.clone())
        );
        assert_eq!(
            validate_cleanup_interval(Duration::from_secs(3601)),
            Err(expected)
        );
    }

    fn signal(pair: &(Mutex<bool>, Condvar)) {
        *pair.0.lock().unwrap() = true;
        pair.1.notify_all();
    }

    fn wait(pair: &(Mutex<bool>, Condvar)) {
        let mut guard = pair.0.lock().unwrap();
        while !*guard {
            guard = pair.1.wait(guard).unwrap();
        }
    }

    async fn wait_until(mut predicate: impl FnMut() -> bool) {
        for _ in 0..50 {
            if predicate() {
                return;
            }
            time::sleep(Duration::from_millis(5)).await;
        }
        assert!(predicate());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_schedule_calls_never_overlap_and_drop_stops_future_runs() {
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let total_runs = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let (a, m, t, g, e) = (
            Arc::clone(&active),
            Arc::clone(&max_active),
            Arc::clone(&total_runs),
            Arc::clone(&gate),
            Arc::clone(&entered),
        );
        let (layer, handle) = build_cleanup_pair(
            Duration::from_millis(5),
            Arc::new(move || {
                let current = a.fetch_add(1, Ordering::SeqCst) + 1;
                m.fetch_max(current, Ordering::SeqCst);
                t.fetch_add(1, Ordering::SeqCst);
                signal(&e);
                wait(&g);
                a.fetch_sub(1, Ordering::SeqCst);
            }),
        );

        time::sleep(Duration::from_millis(15)).await;
        for _ in 0..8 {
            layer.state.schedule_if_due();
        }
        wait(&entered);
        // 在途期间即便超过间隔并发再次触发，也不允许重叠。
        time::sleep(Duration::from_millis(15)).await;
        for _ in 0..8 {
            layer.state.schedule_if_due();
        }
        assert_eq!(total_runs.load(Ordering::SeqCst), 1);
        assert_eq!(max_active.load(Ordering::SeqCst), 1);

        signal(&gate);
        wait_until(|| !layer.state.running.load(Ordering::Acquire)).await;
        time::sleep(Duration::from_millis(15)).await;
        layer.state.schedule_if_due();
        wait_until(|| total_runs.load(Ordering::SeqCst) >= 2).await;
        assert_eq!(total_runs.load(Ordering::SeqCst), 2);
        assert_eq!(max_active.load(Ordering::SeqCst), 1);

        drop(handle);
        assert!(layer.is_stopped());
        time::sleep(Duration::from_millis(15)).await;
        layer.state.schedule_if_due();
        time::sleep(Duration::from_millis(15)).await;
        assert_eq!(total_runs.load(Ordering::SeqCst), 2);
    }
}
