//! Axum 服务构建器、单次运行编排、`drain_timeout` 排空上限与全局共享槽。

#[cfg(feature = "tower-http")]
use std::time::Duration;
use std::{
    fmt,
    future::{Future, IntoFuture},
    net::SocketAddr,
    pin::pin,
    sync::Arc,
};

use axum::Router;
#[cfg(feature = "global")]
use axutils_core::cell::GlobalCell;
use axutils_core::telemetry::{maybe_start_timer, record_operation_event};
use tokio::{net::TcpListener, sync::oneshot, time};

#[cfg(feature = "tower-http")]
use crate::middleware::TimeoutStatus;
#[cfg(feature = "governor")]
use crate::middleware::{GovernorCleanupGuard, GovernorCleanupHandle};
use crate::{
    config::AxumConfig,
    error::AxumError,
    shutdown::{
        self, ActiveGuard, ServeOutcome, Shared, ShutdownHandle, ShutdownReason, StartGuard,
    },
};

/// 进程级全局 [`AxumServer`] 共享槽（启用 `global` feature 后可用）。
#[cfg(feature = "global")]
static GLOBAL_SERVER: GlobalCell<AxumServer> = GlobalCell::new();

/// 返回进程级全局 [`AxumServer`] 共享槽。
///
/// 基于 [`axutils_core::cell::GlobalCell`] 实现，支持一次性初始化（[`GlobalCell::init`]）、
/// 热替换（[`GlobalCell::replace`]）、显式卸载（[`GlobalCell::take`]）以及线程/异步任务级
/// 测试作用域隔离（[`GlobalCell::with_scoped`] / [`GlobalCell::with_scoped_async`]）。
#[cfg(feature = "global")]
#[cfg_attr(docsrs, doc(cfg(feature = "global")))]
pub fn global_server() -> &'static GlobalCell<AxumServer> {
    &GLOBAL_SERVER
}

/// 已完成路由与状态收敛的服务构建器。
///
/// 在 [`Self::build`] 阶段会真实挂载 [`AxumConfig`] 中已启用 feature 对应的全部安全限额
/// Layer（`max_body_bytes`、`service_timeout`、`max_concurrency`），不产生任何网络副作用。
pub struct AxumServerBuilder {
    /// 已注入应用状态、尚未开始监听的路由器。
    pub(crate) router: Router,
    /// 服务有界限额与排空配置。
    pub(crate) config: AxumConfig,
    /// 显式覆盖的全局并发上限（优先于 `config.max_concurrency()`）。
    #[cfg(feature = "tower")]
    pub(crate) concurrency_override: Option<usize>,
    /// 是否禁用 `build()` 自动挂载的最外层默认并发限制（配合内侧手动 `concurrency_limit_layer`）。
    #[cfg(feature = "tower")]
    pub(crate) disable_default_concurrency_limit: bool,
    /// 显式覆盖的请求体最大字节上限（优先于 `config.max_body_bytes()`）。
    #[cfg(feature = "tower-http")]
    pub(crate) body_limit_override: Option<usize>,
    /// 显式覆盖的服务超时时长与状态码（优先于 `config.service_timeout()`）。
    #[cfg(feature = "tower-http")]
    pub(crate) timeout_override: Option<(Duration, TimeoutStatus)>,
    /// 是否在最外层安装内部 request ID 透传与防伪造覆盖。
    #[cfg(feature = "tower-http")]
    pub(crate) request_id_installed: bool,
    /// 是否在业务层外捕获 unwind 并返回脱敏 500。
    #[cfg(feature = "tower-http")]
    pub(crate) catch_panic_installed: bool,
    /// 是否在完成响应时记录脱敏 HTTP 跟踪事件。
    #[cfg(all(feature = "tower-http", feature = "tracing"))]
    pub(crate) http_trace_installed: bool,
    /// 已安装限流器的低频条件清理闭包，仅在服务运行期间由单一后台任务驱动。
    #[cfg(feature = "governor")]
    pub(crate) governor_cleanup: Vec<Arc<dyn Fn() + Send + Sync>>,
    /// 随服务优雅停机自动停止的独立请求驱动 Governor 清理句柄。
    #[cfg(feature = "governor")]
    pub(crate) governor_cleanup_handles: Vec<GovernorCleanupHandle>,
}

impl fmt::Debug for AxumServerBuilder {
    /// 仅输出配置与已启用中间件摘要，不展开内部闭包或路由详情。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("AxumServerBuilder");
        debug.field("config", &self.config);
        #[cfg(feature = "tower")]
        {
            debug
                .field("concurrency_override", &self.concurrency_override)
                .field(
                    "disable_default_concurrency_limit",
                    &self.disable_default_concurrency_limit,
                );
        }
        #[cfg(feature = "tower-http")]
        {
            debug
                .field("body_limit_override", &self.body_limit_override)
                .field("timeout_override", &self.timeout_override)
                .field("request_id_installed", &self.request_id_installed)
                .field("catch_panic_installed", &self.catch_panic_installed);
        }
        #[cfg(all(feature = "tower-http", feature = "tracing"))]
        {
            debug.field("http_trace_installed", &self.http_trace_installed);
        }
        #[cfg(feature = "governor")]
        {
            debug
                .field("governor_cleanup_count", &self.governor_cleanup.len())
                .field(
                    "governor_cleanup_handle_count",
                    &self.governor_cleanup_handles.len(),
                );
        }
        debug.finish_non_exhaustive()
    }
}

impl AxumServerBuilder {
    /// 由收敛后的路由器与配置创建构建器。
    pub(crate) fn new(router: Router, config: AxumConfig) -> Self {
        Self {
            router,
            config,
            #[cfg(feature = "tower")]
            concurrency_override: None,
            #[cfg(feature = "tower")]
            disable_default_concurrency_limit: false,
            #[cfg(feature = "tower-http")]
            body_limit_override: None,
            #[cfg(feature = "tower-http")]
            timeout_override: None,
            #[cfg(feature = "tower-http")]
            request_id_installed: false,
            #[cfg(feature = "tower-http")]
            catch_panic_installed: false,
            #[cfg(all(feature = "tower-http", feature = "tracing"))]
            http_trace_installed: false,
            #[cfg(feature = "governor")]
            governor_cleanup: Vec::new(),
            #[cfg(feature = "governor")]
            governor_cleanup_handles: Vec::new(),
        }
    }

    /// 设置服务的有界安全配置 [`AxumConfig`]；其中所有已启用 feature 的限额均会在
    /// [`Self::build`] 时真实挂载生效。
    #[must_use]
    pub fn config(mut self, config: AxumConfig) -> Self {
        self.config = config;
        self
    }

    /// 组装所有安全限额与可选中间件，并直接返回可供内存 `oneshot` 测试或嵌套复用的 [`Router`]。
    ///
    /// 中间件挂载顺序与 [`Self::build`] 完全一致；注意不启动 `AxumServer` 停机协调器或
    /// Governor 后台清理任务（如需定期清理请使用 [`Self::build`] 或手动持有清理句柄）。
    pub fn into_router(self) -> Router {
        self.assemble().router
    }

    /// 内部按固定安全顺序完成全部中间件组装。
    fn assemble(self) -> Self {
        #[cfg(feature = "tower-http")]
        let builder = self.finalize_inner_tower_http();
        #[cfg(not(feature = "tower-http"))]
        let builder = self;

        #[cfg(feature = "tower")]
        let builder = builder.finalize_tower();

        #[cfg(feature = "tower-http")]
        let builder = builder.finalize_outer_tower_http();

        builder
    }

    /// 完成所有安全限额与可选中间件的有序组装，构建单次运行 [`AxumServer`]。
    ///
    /// 组装顺序（请求从外到内）：
    /// `request_id -> http_trace -> concurrency_limit -> timeout -> catch_panic -> body_limit -> router`。
    /// 此操作纯内存执行，不绑定端口也不访问网络。
    pub fn build(self) -> Result<AxumServer, AxumError> {
        let started = maybe_start_timer!("axutils::axum");
        let builder = self.assemble();

        let result: Result<AxumServer, AxumError> = Ok(AxumServer {
            router: builder.router,
            config: builder.config,
            shared: Arc::new(Shared::new()),
            #[cfg(feature = "governor")]
            governor_cleanup: builder.governor_cleanup,
            #[cfg(feature = "governor")]
            governor_cleanup_handles: Arc::new(builder.governor_cleanup_handles),
        });
        record_operation_event!("axutils::axum", "server_build", &result, started);
        result
    }
}

/// 可克隆的单次运行 Axum HTTP/1 服务实例；所有 clone 共享同一状态机与限流器状态。
#[derive(Clone)]
pub struct AxumServer {
    /// 已挂载全部安全限额与中间件的不可变路由模板。
    router: Router,
    /// 构建时固化的安全限额与排空配置。
    config: AxumConfig,
    /// 所有 clone 共享的单次运行生命周期状态与关闭通知。
    shared: Arc<Shared>,
    /// 已注册的 Governor 清理操作集合。
    #[cfg(feature = "governor")]
    governor_cleanup: Vec<Arc<dyn Fn() + Send + Sync>>,
    /// 随服务停机自动停止的 Governor 清理句柄集合。
    #[cfg(feature = "governor")]
    governor_cleanup_handles: Arc<Vec<GovernorCleanupHandle>>,
}

impl fmt::Debug for AxumServer {
    /// 仅展示配置与清理器数量，绝不展开路由或敏感闭包。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("AxumServer");
        debug.field("config", &self.config);
        #[cfg(feature = "governor")]
        {
            debug
                .field("governor_cleanup_count", &self.governor_cleanup.len())
                .field(
                    "governor_cleanup_handle_count",
                    &self.governor_cleanup_handles.len(),
                );
        }
        debug.finish_non_exhaustive()
    }
}

impl AxumServer {
    /// 返回构建时固化的不可变配置引用。
    #[must_use]
    pub const fn config(&self) -> &AxumConfig {
        &self.config
    }

    /// 返回已完成全套安全限额与中间件挂载的内部 [`Router`] 只读引用。
    ///
    /// 便于在无需绑定本地端口的集成测试中通过 `server.router().clone()` 直接执行内存 `oneshot` 请求。
    #[must_use]
    pub fn router(&self) -> &Router {
        &self.router
    }

    /// 返回与当前服务共享生命周期状态的程序化关闭句柄 [`ShutdownHandle`]。
    #[must_use]
    pub fn shutdown_handle(&self) -> ShutdownHandle {
        ShutdownHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    /// 绑定本地 `addr` 并运行服务，默认监听 [`ShutdownHandle`] 与跨平台 OS 关闭信号。
    ///
    /// 若 `bind` 或 `local_addr` 失败，状态自动回滚至 `Ready`，允许调用方改换地址重试。
    ///
    /// # Errors
    ///
    /// 状态不允许启动、监听绑定失败、信号监听失败或后台任务异常退出时返回 [`AxumError`]。
    pub async fn serve_addr(&self, addr: SocketAddr) -> Result<ServeOutcome, AxumError> {
        let start = StartGuard::reserve(Arc::clone(&self.shared))?;
        let listener = TcpListener::bind(addr).await.map_err(AxumError::from)?;
        let local = listener.local_addr().map_err(AxumError::from)?;
        let active = start.into_active();
        self.run(
            listener,
            local,
            active,
            shutdown::default_shutdown(Arc::clone(&self.shared)),
        )
        .await
    }

    /// 使用已绑定好的 [`TcpListener`] 运行服务，默认监听 [`ShutdownHandle`] 与跨平台 OS 信号。
    ///
    /// # Errors
    ///
    /// 状态不允许启动、本地地址查询失败、信号监听失败或后台任务异常退出时返回 [`AxumError`]。
    pub async fn serve(&self, listener: TcpListener) -> Result<ServeOutcome, AxumError> {
        let start = StartGuard::reserve(Arc::clone(&self.shared))?;
        let local = listener.local_addr().map_err(AxumError::from)?;
        let active = start.into_active();
        self.run(
            listener,
            local,
            active,
            shutdown::default_shutdown(Arc::clone(&self.shared)),
        )
        .await
    }

    /// 使用调用方提供的自定义关闭 future 运行服务（与 [`ShutdownHandle`] 共同驱动关闭）。
    ///
    /// 收到关闭信号后按 `config().drain_timeout()` 限时排空存量连接；超时仍未排空时强制断开
    /// 残留慢连接并在 [`ServeOutcome::drain_timed_out`] 中返回 `true`。
    ///
    /// # Errors
    ///
    /// 状态不允许启动、本地地址查询失败、关闭 future panic 或后台清理任务异常退出时返回
    /// [`AxumError`]。
    pub async fn serve_with_shutdown<F>(
        &self,
        listener: TcpListener,
        shutdown: F,
    ) -> Result<ServeOutcome, AxumError>
    where
        F: Future<Output = ShutdownReason> + Send + 'static,
    {
        let start = StartGuard::reserve(Arc::clone(&self.shared))?;
        let local = listener.local_addr().map_err(AxumError::from)?;
        let active = start.into_active();
        self.run(
            listener,
            local,
            active,
            shutdown::coordinated_custom_shutdown(Arc::clone(&self.shared), shutdown),
        )
        .await
    }

    /// 执行单次监听、限时排空（`drain_timeout`）与后台清理收尾。
    async fn run<F>(
        &self,
        listener: TcpListener,
        local: SocketAddr,
        active: ActiveGuard,
        shutdown: F,
    ) -> Result<ServeOutcome, AxumError>
    where
        F: Future<Output = Result<ShutdownReason, AxumError>> + Send + 'static,
    {
        let started = maybe_start_timer!("axutils::axum");
        let result = self.run_inner(listener, local, active, shutdown).await;
        record_operation_event!("axutils::axum", "server_run", &result, started);
        result
    }

    /// `run` 的核心状态驱动实现，便于外层统一发射脱敏观测事件。
    async fn run_inner<F>(
        &self,
        listener: TcpListener,
        local: SocketAddr,
        active: ActiveGuard,
        shutdown: F,
    ) -> Result<ServeOutcome, AxumError>
    where
        F: Future<Output = Result<ShutdownReason, AxumError>> + Send + 'static,
    {
        let (reason_tx, mut reason_rx) = oneshot::channel();
        let (drain_started_tx, drain_started_rx) = oneshot::channel();
        let graceful = async move {
            let outcome = shutdown.await;
            let _ = reason_tx.send(outcome);
            // 通知外层开始计时 `drain_timeout` 排空上限。
            let _ = drain_started_tx.send(());
        };

        #[cfg(feature = "governor")]
        let cleanup = GovernorCleanupGuard::start(
            &self.governor_cleanup,
            Arc::clone(&self.governor_cleanup_handles),
        );

        let drain_timeout = self.config.drain_timeout();
        let serve_fut = axum::serve(
            listener,
            self.router
                .clone()
                .into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(graceful)
        .into_future();
        let mut serve_fut = pin!(serve_fut);

        // 先并行等待服务提前退出或关闭信号到达；一旦进入 drain 阶段即套用 `drain_timeout` 上限。
        let drain_timed_out = tokio::select! {
            serve_result = &mut serve_fut => {
                serve_result.map_err(AxumError::from)?;
                false
            }
            _ = drain_started_rx => {
                match time::timeout(drain_timeout, &mut serve_fut).await {
                    Ok(serve_result) => {
                        serve_result.map_err(AxumError::from)?;
                        false
                    }
                    Err(_) => {
                        // 超时后显式丢弃 serve_fut 强制中断残留慢连接，防止优雅停机无限阻塞。
                        true
                    }
                }
            }
        };

        // 服务停止后关闭并等待 Governor 定期清理任务退出。
        #[cfg(feature = "governor")]
        cleanup.stop().await?;

        // 关闭协调任务若 panic，通道会在无值发送时关闭，必须报告 BackgroundTask 而非正常停止。
        let reason = reason_rx
            .try_recv()
            .map_err(|_| AxumError::BackgroundTask)??;
        active.finish();
        Ok(ServeOutcome::new(local, reason, drain_timed_out))
    }
}
