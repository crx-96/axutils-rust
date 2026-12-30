//! Governor 可组合 IP 限流 Layer 与服务停机清理守卫（启用 `governor` feature 后可用）。
//!
//! 本模块既保留 [`AxumServerBuilder::with_governor_peer`] 与
//! [`AxumServerBuilder::with_governor_forwarded_headers_unchecked`] 既有快捷入口，也提供
//! 可自由挂载在自定义异常包络中间件内侧的 [`governor_layer`] /
//! [`governor_layer_with_cleanup_interval`]。

use std::{
    fmt,
    future::Future,
    num::NonZeroU32,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    body::Body,
    http::{Request, Response},
};
use tokio::{
    sync::watch::{Sender as WatchSender, channel as watch_channel},
    task::JoinHandle,
    time,
};
use tower::{Layer, Service};
use tower_governor::{
    GovernorLayer,
    governor::GovernorConfigBuilder,
    key_extractor::{KeyExtractor, PeerIpKeyExtractor, SmartIpKeyExtractor},
};

use crate::{
    error::AxumError,
    middleware::{
        governor_cleanup::{
            DEFAULT_CLEANUP_INTERVAL, GovernorCleanupHandle, GovernorCleanupLayer,
            build_cleanup_pair, should_shrink, validate_cleanup_interval,
        },
        governor_key::{
            AllowProbeService, ConfiguredIpKeyExtractor, GovernorRateLimitChecker, IpSource,
            PreExtractedIpKeyExtractor, RateLimitChecker, sanitized_error, validate_governor,
        },
    },
    server::AxumServerBuilder,
};

/// 可自由挂载在任意中间件位置（例如统一异常包装层内侧）的脱敏 Governor 限流 [`Layer`]。
///
/// 超限时返回脱敏 HTTP 429 与保守上界 `Retry-After`（`wait_time.saturating_add(1)`）；
/// IP 提取失败返回脱敏 HTTP 500；不会泄露客户端 IP、请求头或底层限流器明细。
#[derive(Clone)]
pub struct ConfiguredGovernorLayer {
    /// 类型擦除后的底层限流判定器。
    checker: Arc<dyn RateLimitChecker>,
    /// 客户端 IP 提取器。
    extractor: ConfiguredIpKeyExtractor,
    /// 令牌补充周期（用于脱敏诊断展示）。
    replenish_interval: Duration,
    /// 突发配额上限（用于脱敏诊断展示）。
    burst: NonZeroU32,
}

impl ConfiguredGovernorLayer {
    /// 返回配置的客户端 IP 提取策略。
    #[must_use]
    pub const fn ip_source(&self) -> IpSource {
        self.extractor.source()
    }

    /// 返回配置的令牌补充周期。
    #[must_use]
    pub const fn replenish_interval(&self) -> Duration {
        self.replenish_interval
    }

    /// 返回配置的突发配额上限。
    #[must_use]
    pub const fn burst(&self) -> NonZeroU32 {
        self.burst
    }
}

impl fmt::Debug for ConfiguredGovernorLayer {
    /// 仅展示非敏感限流参数，绝不展开内部限流桶或客户端 IP 集合。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfiguredGovernorLayer")
            .field("ip_source", &self.extractor.source())
            .field("replenish_interval", &self.replenish_interval)
            .field("burst", &self.burst)
            .finish_non_exhaustive()
    }
}

impl<S> Layer<S> for ConfiguredGovernorLayer {
    type Service = ConfiguredGovernorService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ConfiguredGovernorService {
            inner,
            checker: Arc::clone(&self.checker),
            extractor: self.extractor,
        }
    }
}

/// [`ConfiguredGovernorLayer`] 包装后的实际 Tower 服务实现。
#[derive(Clone)]
pub struct ConfiguredGovernorService<S> {
    /// 被包装的内层服务。
    inner: S,
    /// 共享限流判定器。
    checker: Arc<dyn RateLimitChecker>,
    /// 客户端 IP 提取器。
    extractor: ConfiguredIpKeyExtractor,
}

impl<S> fmt::Debug for ConfiguredGovernorService<S> {
    /// 脱敏 `Debug`，仅输出 IP 来源策略，不展开内部服务或限流桶明细。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfiguredGovernorService")
            .field("ip_source", &self.extractor.source())
            .finish_non_exhaustive()
    }
}

impl<S, ReqBody> Service<Request<ReqBody>> for ConfiguredGovernorService<S>
where
    S: Service<Request<ReqBody>, Response = Response<Body>>,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = Response<Body>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response<Body>, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request<ReqBody>) -> Self::Future {
        let ip = match self.extractor.extract(&request) {
            Ok(ip) => ip,
            Err(error) => {
                let response = sanitized_error(error);
                return Box::pin(async move { Ok(response) });
            }
        };
        if let Some(rejected) = self.checker.check(ip) {
            return Box::pin(async move { Ok(rejected) });
        }
        Box::pin(self.inner.call(request))
    }
}

/// 构造可组合 Governor 限流 Layer、请求驱动后台清理 Layer 与停机句柄（默认清理间隔 60 秒）。
///
/// 校验 `replenish_interval`（`1ms..=3600s`）与 `burst`（`1..=65,536`）。返回的
/// [`GovernorCleanupHandle`] 可传给 [`AxumServerBuilder::with_governor_cleanup_handle`]
/// 随服务优雅停机自动停止，也可由调用方手动调用 [`GovernorCleanupHandle::stop`] 或直接 `Drop`。
///
/// # Errors
///
/// 参数越界或底层限流配置构造失败时返回 [`AxumError::InvalidConfig`]。
pub fn governor_layer(
    replenish_interval: Duration,
    burst: NonZeroU32,
    ip_source: IpSource,
) -> Result<
    (
        ConfiguredGovernorLayer,
        GovernorCleanupLayer,
        GovernorCleanupHandle,
    ),
    AxumError,
> {
    governor_layer_with_cleanup_interval(
        replenish_interval,
        burst,
        ip_source,
        DEFAULT_CLEANUP_INTERVAL,
    )
}

/// 构造带自定义清理间隔（`1ms..=3600s`）的可组合 Governor 限流 Layer、清理 Layer 与停机句柄。
///
/// # Errors
///
/// 任意参数越界或底层限流配置构造失败时返回 [`AxumError::InvalidConfig`]。
pub fn governor_layer_with_cleanup_interval(
    replenish_interval: Duration,
    burst: NonZeroU32,
    ip_source: IpSource,
    cleanup_interval: Duration,
) -> Result<
    (
        ConfiguredGovernorLayer,
        GovernorCleanupLayer,
        GovernorCleanupHandle,
    ),
    AxumError,
> {
    validate_governor(replenish_interval, burst)?;
    validate_cleanup_interval(cleanup_interval)?;

    let mut builder = GovernorConfigBuilder::default();
    builder.period(replenish_interval).burst_size(burst.get());
    let mut builder = builder.key_extractor(PreExtractedIpKeyExtractor);
    let config = Arc::new(
        builder
            .finish()
            .ok_or(AxumError::InvalidConfig { field: "governor" })?,
    );

    let cleanup_config = Arc::clone(&config);
    let capacity_watermark = Arc::new(AtomicUsize::new(0));
    let cleanup_job: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let limiter = cleanup_config.limiter();
        let before = limiter.len();
        let peak = capacity_watermark
            .fetch_max(before, Ordering::Relaxed)
            .max(before);
        limiter.retain_recent();
        let after = limiter.len();
        if should_shrink(after, peak) {
            limiter.shrink_to_fit();
            capacity_watermark.store(after, Ordering::Relaxed);
        }
    });
    let (cleanup_layer, cleanup_handle) = build_cleanup_pair(cleanup_interval, cleanup_job);

    let probe_service = GovernorLayer::new(config)
        .error_handler(sanitized_error)
        .layer(AllowProbeService);
    let checker: Arc<dyn RateLimitChecker> = Arc::new(GovernorRateLimitChecker {
        service: probe_service,
    });
    let layer = ConfiguredGovernorLayer {
        checker,
        extractor: ConfiguredIpKeyExtractor::new(ip_source),
        replenish_interval,
        burst,
    };
    Ok((layer, cleanup_layer, cleanup_handle))
}

impl AxumServerBuilder {
    /// 按真实 TCP peer IP 安装限流 layer（`replenish_interval` 范围 `1ms..=3600s`，`burst` `1..=65,536`）。
    ///
    /// 超额时返回脱敏 HTTP 429 与保守 `Retry-After`；缺少 `ConnectInfo` 时返回脱敏 HTTP 500。
    ///
    /// # Errors
    ///
    /// 参数越界或底层限流配置构造失败时返回 [`AxumError::InvalidConfig`]。
    pub fn with_governor_peer(
        self,
        replenish_interval: Duration,
        burst: NonZeroU32,
    ) -> Result<Self, AxumError> {
        self.install_governor(replenish_interval, burst, PeerIpKeyExtractor)
    }

    /// 按未经验证的转发头（`Forwarded` / `X-Forwarded-For` / `X-Real-IP`）客户端 IP 安装限流 layer。
    ///
    /// 仅在可信入口代理已清洗客户端伪造转发头的前提下使用。
    ///
    /// # Errors
    ///
    /// 参数越界或底层限流配置构造失败时返回 [`AxumError::InvalidConfig`]。
    pub fn with_governor_forwarded_headers_unchecked(
        self,
        replenish_interval: Duration,
        burst: NonZeroU32,
    ) -> Result<Self, AxumError> {
        self.install_governor(replenish_interval, burst, SmartIpKeyExtractor)
    }

    /// 注册独立构造的 [`GovernorCleanupHandle`]，在服务优雅停机或异常退出时自动停止后台清理。
    #[must_use]
    pub fn with_governor_cleanup_handle(mut self, handle: GovernorCleanupHandle) -> Self {
        self.governor_cleanup_handles.push(handle);
        self
    }

    /// 校验参数、构造 Governor 配置、登记低频条件收缩清理闭包并挂载 layer。
    fn install_governor<K>(
        mut self,
        replenish_interval: Duration,
        burst: NonZeroU32,
        extractor: K,
    ) -> Result<Self, AxumError>
    where
        K: KeyExtractor + Send + Sync + 'static,
        K::Key: Send + Sync,
    {
        validate_governor(replenish_interval, burst)?;
        let mut builder = GovernorConfigBuilder::default();
        builder.period(replenish_interval).burst_size(burst.get());
        let mut builder = builder.key_extractor(extractor);
        let config = Arc::new(
            builder
                .finish()
                .ok_or(AxumError::InvalidConfig { field: "governor" })?,
        );

        let cleanup = Arc::clone(&config);
        let capacity_watermark = Arc::new(AtomicUsize::new(0));
        self.governor_cleanup.push(Arc::new(move || {
            let limiter = cleanup.limiter();
            let before = limiter.len();
            let peak = capacity_watermark
                .fetch_max(before, Ordering::Relaxed)
                .max(before);
            limiter.retain_recent();
            let after = limiter.len();
            if should_shrink(after, peak) {
                limiter.shrink_to_fit();
                capacity_watermark.store(after, Ordering::Relaxed);
            }
        }));

        self.router = self
            .router
            .layer(GovernorLayer::new(config).error_handler(sanitized_error));
        Ok(self)
    }
}

/// 服务运行期间的单一 Governor 后台清理任务守卫（基于 `tokio::time`，零 `futures-timer`）。
///
/// 同时负责在服务停止或异常取消时停止全部已登记的 [`GovernorCleanupHandle`]。
pub(crate) struct GovernorCleanupGuard {
    /// 广播停止状态的 watch 发送端。
    stop: Option<WatchSender<bool>>,
    /// 单个后台定时清理任务句柄。
    handle: Option<JoinHandle<()>>,
    /// 托管给服务的请求驱动清理句柄集合。
    cleanup_handles: Arc<Vec<GovernorCleanupHandle>>,
}

impl GovernorCleanupGuard {
    /// 当存在已注册周期限流器时启动单一后台定期清理任务，并登记随停机停止的清理句柄。
    pub(crate) fn start(
        jobs: &[Arc<dyn Fn() + Send + Sync>],
        cleanup_handles: Arc<Vec<GovernorCleanupHandle>>,
    ) -> Self {
        if jobs.is_empty() {
            return Self {
                stop: None,
                handle: None,
                cleanup_handles,
            };
        }
        let (stop, mut receiver) = watch_channel(false);
        let jobs = jobs.to_vec();
        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = receiver.changed() => {
                        if changed.is_err() || *receiver.borrow() {
                            break;
                        }
                    }
                    _ = time::sleep(DEFAULT_CLEANUP_INTERVAL) => {
                        for job in &jobs {
                            job();
                        }
                    }
                }
            }
        });
        Self {
            stop: Some(stop),
            handle: Some(handle),
            cleanup_handles,
        }
    }

    /// 通知全部清理器停止并等待定时后台任务退出；若定时任务 panic 则返回 [`AxumError::BackgroundTask`]。
    pub(crate) async fn stop(mut self) -> Result<(), AxumError> {
        for cleanup_handle in self.cleanup_handles.iter() {
            cleanup_handle.stop();
        }
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(true);
        }
        if let Some(handle) = self.handle.take()
            && handle.await.is_err()
        {
            return Err(AxumError::BackgroundTask);
        }
        Ok(())
    }
}

impl Drop for GovernorCleanupGuard {
    /// 异常路径无法 `.await`，确保立即广播停止并停止所有清理句柄。
    fn drop(&mut self) {
        for cleanup_handle in self.cleanup_handles.iter() {
            cleanup_handle.stop();
        }
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(true);
        }
    }
}
