//! 单次服务生命周期状态机、关闭原因裁决与跨平台 OS 信号集成。
//!
//! 操作系统关闭信号监听直接复用 `axutils-rt`（启用 `signal` feature），彻底消除重复的
//! 平台条件编译信号代码。

use std::{
    fmt,
    future::Future,
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use axutils_rt::{RtError, ShutdownReason as RtShutdownReason, wait_for_shutdown};
use tokio::sync::Notify;

use crate::error::AxumError;

/// 首个触发优雅关闭的原因。
///
/// # Examples
///
/// ```
/// use axutils_axum::ShutdownReason;
///
/// assert_eq!(ShutdownReason::Programmatic.to_string(), "programmatic");
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ShutdownReason {
    /// 通过 [`ShutdownHandle`] 触发的程序化关闭。
    Programmatic,
    /// 跨平台 Ctrl+C 中断信号。
    CtrlC,
    /// Unix 平台 `SIGTERM` 终止信号。
    Sigterm,
    /// 宿主或测试提供的非敏感标签；`Display` 会输出该标签，禁止放入敏感凭据。
    Custom(String),
}

impl fmt::Display for ShutdownReason {
    /// 格式化关闭原因标签。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Programmatic => f.write_str("programmatic"),
            Self::CtrlC => f.write_str("ctrl-c"),
            Self::Sigterm => f.write_str("sigterm"),
            Self::Custom(label) => write!(f, "custom:{label}"),
        }
    }
}

/// 单次服务运行结束后的绑定地址、首个关闭原因与排空结果摘要。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServeOutcome {
    /// 实际绑定的本地监听地址（包含端口 `0` 分配的真实端口）。
    local_addr: SocketAddr,
    /// 首次进入排空阶段时裁决的关闭原因。
    reason: ShutdownReason,
    /// 是否因超过 `drain_timeout` 上限而强制中断残留慢连接退出。
    drain_timed_out: bool,
}

impl ServeOutcome {
    /// 在服务与后台清理任务结束时构造运行结果。
    pub(crate) fn new(
        local_addr: SocketAddr,
        reason: ShutdownReason,
        drain_timed_out: bool,
    ) -> Self {
        Self {
            local_addr,
            reason,
            drain_timed_out,
        }
    }

    /// 返回实际监听地址。
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// 返回首个触发关闭的原因。
    #[must_use]
    pub const fn reason(&self) -> &ShutdownReason {
        &self.reason
    }

    /// 返回优雅停机排空是否触发了 `drain_timeout` 强制超时退出。
    #[must_use]
    pub const fn drain_timed_out(&self) -> bool {
        self.drain_timed_out
    }
}

/// 所有 [`crate::AxumServer`] clone 共享的单次运行状态机。
#[derive(Clone, Debug)]
pub(crate) enum Phase {
    /// 初始就绪态，尚未启动，可申请唯一启动权。
    Ready,
    /// 已取得启动权，正在绑定或检查 listener；失败时自动回滚至 `Ready`。
    Starting,
    /// 正在服务，可接受首次关闭请求。
    Running,
    /// 已收到关闭请求，停止接收新连接并排空存量连接；记录首个关闭原因。
    Draining(ShutdownReason),
    /// 正常关闭完成（含排空超时后受控强制退出），不可重启。
    Stopped,
    /// 服务任务被取消、panic 或异常中止，不可复用。
    Abandoned,
}

/// 同一服务实例所有 clone 共享的生命周期状态与程序化关闭通知。
pub(crate) struct Shared {
    /// 生命周期状态锁；临界区内仅执行同步读写，不跨 `.await`。
    pub(crate) phase: Mutex<Phase>,
    /// 唤醒关闭协调任务的持久通知（`notify_one` 保存提前到达的许可）。
    pub(crate) notify: Notify,
}

impl Shared {
    /// 创建处于 `Ready` 态的独立服务共享状态。
    pub(crate) fn new() -> Self {
        Self {
            phase: Mutex::new(Phase::Ready),
            notify: Notify::new(),
        }
    }

    /// 获取状态互斥锁；即使先前临界区发生过锁毒化也安全恢复，避免 `Drop` 路径二次 panic。
    pub(crate) fn lock_phase(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// 可克隆的程序化关闭句柄，与对应的 [`crate::AxumServer`] 共享同一单次运行状态机。
#[derive(Clone)]
pub struct ShutdownHandle {
    /// 与服务实例共享的生命周期状态。
    pub(crate) shared: Arc<Shared>,
}

impl fmt::Debug for ShutdownHandle {
    /// 仅输出类型名，不在 `Debug` 路径中竞争内部状态锁。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShutdownHandle").finish_non_exhaustive()
    }
}

impl ShutdownHandle {
    /// 请求优雅关闭。首次在 `Running` 态调用时记录 `reason` 并唤醒关闭协调器；
    /// `Draining` 期间重复调用幂等返回首个原因。
    ///
    /// # Errors
    ///
    /// - `Ready` / `Starting` 返回 [`AxumError::NotRunning`]；
    /// - `Stopped` 返回 [`AxumError::AlreadyStopped`]；
    /// - `Abandoned` 返回 [`AxumError::Abandoned`]。
    pub fn shutdown(&self, reason: ShutdownReason) -> Result<ShutdownReason, AxumError> {
        let mut phase = self.shared.lock_phase();
        match &*phase {
            Phase::Running => {
                *phase = Phase::Draining(reason.clone());
                self.shared.notify.notify_one();
                Ok(reason)
            }
            Phase::Draining(first) => Ok(first.clone()),
            Phase::Stopped => Err(AxumError::AlreadyStopped),
            Phase::Abandoned => Err(AxumError::Abandoned),
            Phase::Ready | Phase::Starting => Err(AxumError::NotRunning),
        }
    }
}

/// 启动阶段占位守卫；bind 失败或提前取消时自动回滚至 [`Phase::Ready`]。
pub(crate) struct StartGuard {
    /// 尚未激活为运行态的共享状态；进入 `Running` 后移交并置为 `None`。
    shared: Option<Arc<Shared>>,
}

impl StartGuard {
    /// 仅允许 `Ready -> Starting` 迁移，阻止并发重复启动。
    pub(crate) fn reserve(shared: Arc<Shared>) -> Result<Self, AxumError> {
        let mut phase = shared.lock_phase();
        match *phase {
            Phase::Ready => {
                *phase = Phase::Starting;
                drop(phase);
                Ok(Self {
                    shared: Some(shared),
                })
            }
            Phase::Starting | Phase::Running | Phase::Draining(_) => Err(AxumError::AlreadyRunning),
            Phase::Stopped => Err(AxumError::AlreadyStopped),
            Phase::Abandoned => Err(AxumError::Abandoned),
        }
    }

    /// 监听就绪后推进至 [`Phase::Running`] 并转换为运行期守卫 [`ActiveGuard`]。
    pub(crate) fn into_active(mut self) -> ActiveGuard {
        let shared = self
            .shared
            .take()
            .expect("StartGuard must hold shared state before activation");
        *shared.lock_phase() = Phase::Running;
        ActiveGuard {
            shared: Some(shared),
        }
    }
}

impl Drop for StartGuard {
    /// 未激活时自动回滚 `Starting -> Ready`。
    fn drop(&mut self) {
        if let Some(shared) = self.shared.take() {
            *shared.lock_phase() = Phase::Ready;
        }
    }
}

/// 运行期异常退出守卫；若未显式调用 [`Self::finish`]，析构时自动标记 [`Phase::Abandoned`]。
pub(crate) struct ActiveGuard {
    /// 当前运行服务的共享状态；正常结束置为 `None`。
    shared: Option<Arc<Shared>>,
}

impl ActiveGuard {
    /// 标记服务受控关闭完成，推进至 [`Phase::Stopped`] 终态。
    pub(crate) fn finish(mut self) {
        if let Some(shared) = self.shared.take() {
            *shared.lock_phase() = Phase::Stopped;
        }
    }
}

impl Drop for ActiveGuard {
    /// 异常取消或失败返回时标记 `Abandoned` 并唤醒可能挂起的关闭协调任务。
    fn drop(&mut self) {
        if let Some(shared) = self.shared.take() {
            *shared.lock_phase() = Phase::Abandoned;
            shared.notify.notify_one();
        }
    }
}

/// 在单次临界区内裁决首个关闭原因并推进至 `Draining`。
fn record_shutdown(
    shared: &Shared,
    result: Result<ShutdownReason, AxumError>,
) -> Result<ShutdownReason, AxumError> {
    let mut phase = shared.lock_phase();
    match (result, &*phase) {
        (Ok(reason), Phase::Running) => {
            *phase = Phase::Draining(reason.clone());
            Ok(reason)
        }
        (Ok(_), Phase::Draining(first)) => Ok(first.clone()),
        (Err(error), Phase::Running) => {
            *phase = Phase::Draining(ShutdownReason::Programmatic);
            Err(error)
        }
        (other, _) => other,
    }
}

/// 读取由程序化通知唤醒时已登记的关闭原因。
fn read_notified_reason(shared: &Shared) -> ShutdownReason {
    let phase = shared.lock_phase();
    match &*phase {
        Phase::Draining(reason) => reason.clone(),
        _ => ShutdownReason::Programmatic,
    }
}

/// 等待宿主自定义关闭 future 或程序化关闭句柄。
pub(crate) async fn coordinated_custom_shutdown<F>(
    shared: Arc<Shared>,
    shutdown: F,
) -> Result<ShutdownReason, AxumError>
where
    F: Future<Output = ShutdownReason>,
{
    tokio::select! {
        _ = shared.notify.notified() => Ok(read_notified_reason(&shared)),
        reason = shutdown => record_shutdown(&shared, Ok(reason)),
    }
}

/// 等待程序化关闭句柄或通过 `axutils-rt` 监听的操作系统关闭信号。
pub(crate) async fn default_shutdown(shared: Arc<Shared>) -> Result<ShutdownReason, AxumError> {
    tokio::select! {
        _ = shared.notify.notified() => Ok(read_notified_reason(&shared)),
        result = wait_os_signal() => record_shutdown(&shared, result),
    }
}

/// 复用 `axutils_rt::wait_for_shutdown` 监听跨平台关闭信号并映射为 [`ShutdownReason`]。
async fn wait_os_signal() -> Result<ShutdownReason, AxumError> {
    match wait_for_shutdown().await {
        Ok(RtShutdownReason::CtrlC) => Ok(ShutdownReason::CtrlC),
        #[cfg(unix)]
        Ok(RtShutdownReason::SigTerm) => Ok(ShutdownReason::Sigterm),
        Ok(_) => Ok(ShutdownReason::CtrlC),
        Err(RtError::RuntimeRequired) => Err(AxumError::RuntimeRequired),
        Err(RtError::Signal { kind }) => Err(AxumError::Signal { kind }),
        Err(_) => Err(AxumError::BackgroundTask),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        future::Future,
        io,
        pin::Pin,
        sync::{
            Arc, PoisonError,
            atomic::{AtomicBool, Ordering},
        },
        task::{Context, Poll},
        thread,
        time::Duration,
    };

    use tokio::time;

    use super::{
        ActiveGuard, Phase, Shared, ShutdownHandle, ShutdownReason, StartGuard,
        coordinated_custom_shutdown, read_notified_reason, record_shutdown,
    };
    use crate::error::AxumError;

    struct PendingSignal(Arc<AtomicBool>);

    impl Future for PendingSignal {
        type Output = ShutdownReason;

        fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
            Poll::Pending
        }
    }

    impl Drop for PendingSignal {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn poison_shared(phase: Phase) -> Arc<Shared> {
        let shared = Arc::new(Shared::new());
        *shared.phase.lock().unwrap() = phase;
        let cloned = Arc::clone(&shared);
        let _ = thread::spawn(move || {
            let _guard = cloned.phase.lock().unwrap();
            panic!("intentional poison for Axum shutdown mutex test");
        })
        .join();
        assert!(shared.phase.is_poisoned());
        shared
    }

    fn read_phase(shared: &Shared) -> Phase {
        shared
            .phase
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    #[tokio::test]
    async fn cancellation_before_first_poll_releases_signal_and_marks_abandoned() {
        let shared = Arc::new(Shared::new());
        *shared.phase.lock().unwrap() = Phase::Running;
        let dropped = Arc::new(AtomicBool::new(false));
        let shutdown =
            coordinated_custom_shutdown(Arc::clone(&shared), PendingSignal(Arc::clone(&dropped)));
        drop(ActiveGuard {
            shared: Some(Arc::clone(&shared)),
        });

        let reason = time::timeout(Duration::from_millis(100), shutdown)
            .await
            .expect("early cancellation must remain observable")
            .unwrap();
        assert_eq!(reason, ShutdownReason::Programmatic);
        assert!(dropped.load(Ordering::SeqCst));
        assert!(matches!(read_phase(&shared), Phase::Abandoned));
    }

    #[test]
    fn poisoned_guards_and_handle_recover_cleanly() {
        let starting = poison_shared(Phase::Starting);
        drop(StartGuard {
            shared: Some(Arc::clone(&starting)),
        });
        assert!(matches!(read_phase(&starting), Phase::Ready));

        let running = poison_shared(Phase::Running);
        let handle = ShutdownHandle {
            shared: Arc::clone(&running),
        };
        assert_eq!(
            handle
                .shutdown(ShutdownReason::Custom("first".into()))
                .unwrap(),
            ShutdownReason::Custom("first".into())
        );
        assert_eq!(
            handle.shutdown(ShutdownReason::Programmatic).unwrap(),
            ShutdownReason::Custom("first".into())
        );

        let signal_fail = poison_shared(Phase::Running);
        let err = record_shutdown(
            &signal_fail,
            Err(AxumError::Signal {
                kind: io::ErrorKind::Other,
            }),
        )
        .unwrap_err();
        assert_eq!(
            err,
            AxumError::Signal {
                kind: io::ErrorKind::Other
            }
        );
        assert_eq!(
            read_notified_reason(&signal_fail),
            ShutdownReason::Programmatic
        );
    }
}
