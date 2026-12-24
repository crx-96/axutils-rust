//! 单次服务生命周期、关闭原因和跨任务通知。

use std::{
    fmt,
    future::Future,
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use super::AxumError;
use tokio::{signal, sync::Notify};

/// 首个触发 graceful shutdown 的可扩展原因。
/// # Examples
/// ```rust
/// # use axutils::axum::*;
/// # #[cfg(feature = "axum")] {
/// assert_eq!(AxumShutdownReason::Programmatic.to_string(), "programmatic");
/// # }
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum AxumShutdownReason {
    /// 由 AxumShutdownHandle 触发。
    Programmatic,
    /// 跨平台 Ctrl+C。
    CtrlC,
    /// Unix SIGTERM。
    Sigterm,
    /// 宿主或测试提供的非敏感标签；Display 会包含该值，不能放 secret。
    Custom(String),
}
impl fmt::Display for AxumShutdownReason {
    /// 输出固定原因标签；自定义原因按调用方提供的非敏感文本展示。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Programmatic => f.write_str("programmatic"),
            Self::CtrlC => f.write_str("ctrl-c"),
            Self::Sigterm => f.write_str("sigterm"),
            Self::Custom(v) => write!(f, "custom:{v}"),
        }
    }
}
/// 一次 serve 完成后的地址和关闭原因。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AxumServeOutcome {
    /// 实际绑定的地址，包括由操作系统分配的临时端口。
    local_addr: SocketAddr,
    /// 首次进入 draining 时记录的关闭原因。
    reason: AxumShutdownReason,
}
impl AxumServeOutcome {
    /// 在服务与受管后台任务完成关闭后创建执行结果。
    pub(crate) fn new(local_addr: SocketAddr, reason: AxumShutdownReason) -> Self {
        Self { local_addr, reason }
    }
    /// 返回实际监听地址，包括端口 0 bind 后的真实端口。
    /// # Examples
    /// ```rust,no_run
    /// # use axutils::axum::*;
    /// # use tokio::net::TcpListener;
    /// # async fn example(server: AxumServer, listener: TcpListener)->Result<(),AxumError>{
    /// let outcome=server.serve_with_shutdown(listener,async{AxumShutdownReason::Programmatic}).await?;let _=outcome.local_addr();
    /// # Ok(()) }
    /// ```
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
    /// 返回首个关闭原因。
    /// # Examples
    /// ```rust,no_run
    /// # use axutils::axum::*;
    /// # use tokio::net::TcpListener;
    /// # async fn example(server: AxumServer, listener: TcpListener)->Result<(),AxumError>{
    /// let outcome=server.serve_with_shutdown(listener,async{AxumShutdownReason::Programmatic}).await?;assert_eq!(outcome.reason(),&AxumShutdownReason::Programmatic);
    /// # Ok(()) }
    /// ```
    pub fn reason(&self) -> &AxumShutdownReason {
        &self.reason
    }
}

/// 所有 server clone 共享的单次运行状态；锁保护检查和状态迁移的原子性。
#[derive(Clone, Debug)]
pub(super) enum Phase {
    /// 尚未开始，可申请启动。
    Ready,
    /// 已取得启动权，正在 bind 或检查 listener；失败可回滚。
    Starting,
    /// 正在服务，可以接受首次关闭请求。
    Running,
    /// 已请求停止接收新请求并排空已有请求；保存首个原因。
    Draining(AxumShutdownReason),
    /// 已完成正常关闭，不能重启。
    Stopped,
    /// 运行 future 被取消、panic 或异常离开，不能复用。
    Abandoned,
}
/// 服务身份及程序化关闭通知；不存在每个 clone 独立的启动机会。
pub(super) struct Shared {
    /// 生命周期状态；临界区仅执行同步检查和迁移，不跨 await。
    pub(super) phase: Mutex<Phase>,
    /// 唤醒唯一的关闭协调 future；notify_one 允许保存提前到达的通知。
    pub(super) notify: Notify,
}
impl Shared {
    /// 创建尚未启动的独立服务身份。
    pub(super) fn new() -> Self {
        Self {
            phase: Mutex::new(Phase::Ready),
            notify: Notify::new(),
        }
    }

    /// 获取生命周期状态锁；即使先前持有者在临界区内 panic 导致锁毒化，仍恢复内部状态，
    /// 避免在状态查询、迁移或 `Drop` 路径中触发二次 panic。
    pub(super) fn lock_phase(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// 可 clone 的程序化关闭句柄；clone 共享同一服务身份。
///
/// # Examples
/// ```rust
/// # use axutils::axum::*;
/// # #[cfg(feature = "axum")] {
/// let server = AxumApp::new().into_server_builder().build().unwrap();
/// let _handle = server.shutdown_handle();
/// # }
/// ```
#[derive(Clone)]
pub struct AxumShutdownHandle {
    /// 与 server 共用的状态和通知，不拥有额外监听器或启动权。
    pub(super) shared: Arc<Shared>,
}

impl fmt::Debug for AxumShutdownHandle {
    /// 仅输出类型名称，不在格式化路径加锁读取内部状态机。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AxumShutdownHandle").finish_non_exhaustive()
    }
}
impl AxumShutdownHandle {
    /// 请求 graceful shutdown。首次调用保存原因；draining 期间重复调用返回原原因。
    ///
    /// Ready/Starting 返回 NotRunning，Stopped/Abandoned 返回对应终态错误。
    /// # Examples
    /// ```rust
    /// # use axutils::axum::*;
    /// # #[cfg(feature = "axum")] {
    /// let server = AxumApp::new().into_server_builder().build().unwrap();
    /// assert!(matches!(
    ///     server
    ///         .shutdown_handle()
    ///         .shutdown(AxumShutdownReason::Programmatic),
    ///     Err(AxumError::NotRunning)
    /// ));
    /// # }
    /// ```
    pub fn shutdown(&self, reason: AxumShutdownReason) -> Result<AxumShutdownReason, AxumError> {
        // 在同一临界区确定首个关闭原因，重复调用只读取它，不能覆盖。
        let mut phase = self.shared.lock_phase();
        match &*phase {
            Phase::Running => {
                *phase = Phase::Draining(reason.clone());
                // 关闭协调任务可能尚未首次 poll；保存许可以避免丢失提前通知。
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

/// 预留启动权的守卫；bind 失败或启动阶段取消时自动恢复 Ready。
pub(super) struct StartGuard {
    /// 尚未移交给运行阶段的服务身份；进入 Running 后置为 None。
    shared: Option<Arc<Shared>>,
}
impl StartGuard {
    /// 仅允许 Ready 进入 Starting；其他状态返回对应生命周期错误。
    pub(super) fn reserve(shared: Arc<Shared>) -> Result<Self, AxumError> {
        // 状态检查和占位在同一把锁下完成，阻止 server clone 并发启动。
        let mut p = shared.lock_phase();
        match *p {
            Phase::Ready => {
                *p = Phase::Starting;
                drop(p);
                Ok(Self {
                    shared: Some(shared),
                })
            }
            Phase::Starting | Phase::Running | Phase::Draining(_) => Err(AxumError::AlreadyRunning),
            Phase::Stopped => Err(AxumError::AlreadyStopped),
            Phase::Abandoned => Err(AxumError::Abandoned),
        }
    }
    /// listener 已就绪：推进到 Running 并移交服务身份给运行阶段守卫。
    pub(super) fn into_active(mut self) -> ActiveGuard {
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
    /// 只回滚未进入 Running 的 Starting 占位；外部调用在 Starting 阶段只读，状态必为 Starting。
    fn drop(&mut self) {
        if let Some(shared) = self.shared.take() {
            *shared.lock_phase() = Phase::Ready;
        }
    }
}
/// 运行期间的异常退出守卫；未显式 finish 时标记 Abandoned 并释放关闭协调任务。
pub(super) struct ActiveGuard {
    /// 当前运行服务的共享状态；正常完成关闭后置为 None。
    shared: Option<Arc<Shared>>,
}
impl ActiveGuard {
    /// 标记正常关闭完成，推进至 Stopped 终态并解除异常退出回滚。
    pub(super) fn finish(mut self) {
        if let Some(shared) = self.shared.take() {
            *shared.lock_phase() = Phase::Stopped;
        }
    }
}
impl Drop for ActiveGuard {
    /// 取消或错误返回不能被误报为 Stopped，同时确保提前通知不会丢失。
    fn drop(&mut self) {
        if let Some(shared) = self.shared.take() {
            *shared.lock_phase() = Phase::Abandoned;
            // Axum 将 graceful future 放入独立 task；它可能尚未首次 poll，必须保存通知许可。
            shared.notify.notify_one();
        }
    }
}
/// 在单次临界区内裁决首个关闭原因并推进至 Draining；已处于 Draining 时保留原原因。
///
/// 若在 Running 态收到信号监听错误，则先推进为程序化 Draining 再透传该错误，由调用方按
/// 失败路径交由 [`ActiveGuard`] 收尾至 Abandoned；其他状态收到错误则原样透传。
fn record_shutdown(
    shared: &Shared,
    result: Result<AxumShutdownReason, AxumError>,
) -> Result<AxumShutdownReason, AxumError> {
    let mut phase = shared.lock_phase();
    match (result, &*phase) {
        (Ok(reason), Phase::Running) => {
            *phase = Phase::Draining(reason.clone());
            Ok(reason)
        }
        (Ok(_), Phase::Draining(first)) => Ok(first.clone()),
        // 信号监听失败时先标记进入 Draining 避免重复启动，再透传错误让外层跳过 finish() 进入 Abandoned。
        (Err(error), Phase::Running) => {
            *phase = Phase::Draining(AxumShutdownReason::Programmatic);
            Err(error)
        }
        // 已处于 Draining/Stopped/Abandoned 时不再覆写状态，直接透传结果或信号错误。
        (other, _) => other,
    }
}

/// 读取由程序化通知唤醒时已登记的关闭原因；异常中止时返回默认程序化标签而不覆盖终态。
fn read_notified_reason(shared: &Shared) -> AxumShutdownReason {
    let phase = shared.lock_phase();
    match &*phase {
        Phase::Draining(reason) => reason.clone(),
        _ => AxumShutdownReason::Programmatic,
    }
}

/// 等待宿主 future 或程序化通知，在单次加锁中确定首个关闭原因并推进至 Draining。
pub(super) async fn coordinated_custom_shutdown<F>(
    shared: Arc<Shared>,
    shutdown: F,
) -> Result<AxumShutdownReason, AxumError>
where
    F: Future<Output = AxumShutdownReason>,
{
    // 获胜分支返回后丢弃另一个 future；这也释放宿主关闭 future 捕获的资源。
    tokio::select! {
        _ = shared.notify.notified() => Ok(read_notified_reason(&shared)),
        reason = shutdown => record_shutdown(&shared, Ok(reason)),
    }
}

/// 等待程序化通知或平台信号，在单次加锁中确定首个关闭原因或保留信号错误。
pub(super) async fn default_shutdown(shared: Arc<Shared>) -> Result<AxumShutdownReason, AxumError> {
    // 信号监听只在服务运行时启动，库初始化与 builder 构造不修改信号状态。
    tokio::select! {
        _ = shared.notify.notified() => Ok(read_notified_reason(&shared)),
        result = wait_os_signal() => record_shutdown(&shared, result),
    }
}
#[cfg(unix)]
/// Unix 上同时监听 Ctrl+C 和 SIGTERM，返回先到达的信号类别。
async fn wait_os_signal() -> Result<AxumShutdownReason, AxumError> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).map_err(AxumError::Signal)?;
    tokio::select! {
        result = signal::ctrl_c() => { result.map_err(AxumError::Signal)?; Ok(AxumShutdownReason::CtrlC) },
        _ = term.recv() => Ok(AxumShutdownReason::Sigterm),
    }
}
#[cfg(not(unix))]
/// 非 Unix 平台使用 Tokio 的 Ctrl+C 监听，保持跨平台关闭入口一致。
async fn wait_os_signal() -> Result<AxumShutdownReason, AxumError> {
    signal::ctrl_c().await.map_err(AxumError::Signal)?;
    Ok(AxumShutdownReason::CtrlC)
}

#[cfg(test)]
mod tests {
    use super::{
        ActiveGuard, AxumShutdownHandle, StartGuard, coordinated_custom_shutdown,
        read_notified_reason, record_shutdown,
    };
    use crate::axum::{
        AxumError, AxumShutdownReason,
        shutdown::{Phase, Shared},
    };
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

    struct PendingSignal(Arc<AtomicBool>);

    impl Future for PendingSignal {
        type Output = AxumShutdownReason;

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
    async fn regression_cancellation_before_shutdown_first_poll_releases_signal() {
        let shared = Arc::new(Shared::new());
        *shared.phase.lock().unwrap() = Phase::Running;
        let dropped = Arc::new(AtomicBool::new(false));
        let shutdown = coordinated_custom_shutdown(shared.clone(), PendingSignal(dropped.clone()));
        drop(ActiveGuard {
            shared: Some(shared.clone()),
        });

        let reason = time::timeout(Duration::from_millis(100), shutdown)
            .await
            .expect("early cancellation must remain observable before the first signal poll")
            .unwrap();
        assert_eq!(reason, AxumShutdownReason::Programmatic);
        assert!(dropped.load(Ordering::SeqCst));
        assert!(matches!(*shared.phase.lock().unwrap(), Phase::Abandoned));
    }

    #[test]
    fn poisoned_start_guard_drop_recovers_to_ready_without_panic() {
        let shared = poison_shared(Phase::Starting);
        drop(StartGuard {
            shared: Some(Arc::clone(&shared)),
        });
        assert!(matches!(read_phase(&shared), Phase::Ready));
    }

    #[tokio::test]
    async fn poisoned_active_guard_drop_recovers_to_abandoned_and_notifies() {
        let shared = poison_shared(Phase::Running);
        let dropped = Arc::new(AtomicBool::new(false));
        let shutdown =
            coordinated_custom_shutdown(Arc::clone(&shared), PendingSignal(Arc::clone(&dropped)));
        drop(ActiveGuard {
            shared: Some(Arc::clone(&shared)),
        });

        let reason = time::timeout(Duration::from_millis(100), shutdown)
            .await
            .expect("poisoned ActiveGuard drop must still notify shutdown coordinator")
            .unwrap();
        assert_eq!(reason, AxumShutdownReason::Programmatic);
        assert!(dropped.load(Ordering::SeqCst));
        assert!(matches!(read_phase(&shared), Phase::Abandoned));
    }

    #[test]
    fn poisoned_shutdown_handle_preserves_state_machine_semantics() {
        let ready = poison_shared(Phase::Ready);
        let ready_handle = AxumShutdownHandle {
            shared: Arc::clone(&ready),
        };
        assert!(matches!(
            ready_handle.shutdown(AxumShutdownReason::Programmatic),
            Err(AxumError::NotRunning)
        ));

        let starting = poison_shared(Phase::Starting);
        let starting_handle = AxumShutdownHandle {
            shared: Arc::clone(&starting),
        };
        assert!(matches!(
            starting_handle.shutdown(AxumShutdownReason::Programmatic),
            Err(AxumError::NotRunning)
        ));

        let running = poison_shared(Phase::Running);
        let running_handle = AxumShutdownHandle {
            shared: Arc::clone(&running),
        };
        assert_eq!(
            running_handle
                .shutdown(AxumShutdownReason::Custom("first".into()))
                .unwrap(),
            AxumShutdownReason::Custom("first".into())
        );
        assert!(matches!(
            read_phase(&running),
            Phase::Draining(AxumShutdownReason::Custom(ref tag)) if tag == "first"
        ));
        assert_eq!(
            running_handle
                .shutdown(AxumShutdownReason::Programmatic)
                .unwrap(),
            AxumShutdownReason::Custom("first".into())
        );

        let stopped = poison_shared(Phase::Stopped);
        let stopped_handle = AxumShutdownHandle { shared: stopped };
        assert!(matches!(
            stopped_handle.shutdown(AxumShutdownReason::Programmatic),
            Err(AxumError::AlreadyStopped)
        ));

        let abandoned = poison_shared(Phase::Abandoned);
        let abandoned_handle = AxumShutdownHandle { shared: abandoned };
        assert!(matches!(
            abandoned_handle.shutdown(AxumShutdownReason::Programmatic),
            Err(AxumError::Abandoned)
        ));
    }

    #[test]
    fn poisoned_start_reserve_activate_and_finish_reach_stopped() {
        let ready = poison_shared(Phase::Ready);
        let guard = StartGuard::reserve(Arc::clone(&ready)).unwrap();
        assert!(matches!(read_phase(&ready), Phase::Starting));

        let active = guard.into_active();
        assert!(matches!(read_phase(&ready), Phase::Running));

        active.finish();
        assert!(matches!(read_phase(&ready), Phase::Stopped));

        for busy in [
            Phase::Starting,
            Phase::Running,
            Phase::Draining(AxumShutdownReason::Programmatic),
        ] {
            let shared = poison_shared(busy);
            assert!(matches!(
                StartGuard::reserve(shared),
                Err(AxumError::AlreadyRunning)
            ));
        }

        assert!(matches!(
            StartGuard::reserve(poison_shared(Phase::Stopped)),
            Err(AxumError::AlreadyStopped)
        ));
        assert!(matches!(
            StartGuard::reserve(poison_shared(Phase::Abandoned)),
            Err(AxumError::Abandoned)
        ));
    }

    #[test]
    fn poisoned_record_shutdown_and_read_notified_reason_recover_cleanly() {
        let running = poison_shared(Phase::Running);
        let custom = AxumShutdownReason::Custom("poison".into());
        assert_eq!(
            record_shutdown(&running, Ok(custom.clone())).unwrap(),
            custom
        );
        assert_eq!(read_notified_reason(&running), custom);
        assert_eq!(
            record_shutdown(&running, Ok(AxumShutdownReason::Programmatic)).unwrap(),
            custom
        );

        let signal_fail = poison_shared(Phase::Running);
        let err = record_shutdown(
            &signal_fail,
            Err(AxumError::Signal(io::Error::other("sig"))),
        )
        .unwrap_err();
        assert!(matches!(err, AxumError::Signal(_)));
        assert!(matches!(
            read_phase(&signal_fail),
            Phase::Draining(AxumShutdownReason::Programmatic)
        ));

        let abandoned = poison_shared(Phase::Abandoned);
        assert_eq!(
            read_notified_reason(&abandoned),
            AxumShutdownReason::Programmatic
        );
        assert!(matches!(read_phase(&abandoned), Phase::Abandoned));
    }
}
