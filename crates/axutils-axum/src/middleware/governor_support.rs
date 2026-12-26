//! Governor 限流适配、脱敏 429 响应与基于 `tokio::time` 的低频条件收缩后台清理。
//!
//! 相比 3.x：
//! - 彻底移除 `futures-timer`，清理循环直接使用 `tokio::time::sleep`；
//! - 清理回调不再每次无条件调用昂贵的 `shrink_to_fit()`，而是仅在淘汰后当前条目数低于
//!   历史峰值容量水位的 `1/4`（`len < capacity_watermark / 4`）时执行条件收缩。

use std::{
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    body::Body,
    http::{HeaderValue, Response, StatusCode, header::RETRY_AFTER},
};
use tokio::{
    sync::watch::{Sender as WatchSender, channel as watch_channel},
    task::JoinHandle,
    time,
};
use tower_governor::{
    GovernorLayer,
    errors::GovernorError,
    governor::{GovernorConfig, GovernorConfigBuilder},
    key_extractor::{KeyExtractor, PeerIpKeyExtractor, SmartIpKeyExtractor},
};

use crate::{error::AxumError, server::AxumServerBuilder};

/// 触发条件收缩的最小峰值水位阈值，避免极小表频繁缩容。
const MIN_SHRINK_WATERMARK: usize = 64;

/// 定期清理 stale key 的时间间隔（60 秒）。
const CLEANUP_INTERVAL: Duration = Duration::from_secs(60);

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
        let config: Arc<GovernorConfig<K, _>> = Arc::new(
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

/// 判断清理后的条目数是否低于峰值容量水位的 `1/4`，满足条件才执行 `shrink_to_fit()`。
const fn should_shrink(current_len: usize, capacity_watermark: usize) -> bool {
    capacity_watermark >= MIN_SHRINK_WATERMARK && current_len < capacity_watermark / 4
}

/// 校验限流补充周期与突发配额边界。
fn validate_governor(interval: Duration, burst: NonZeroU32) -> Result<(), AxumError> {
    if !(Duration::from_millis(1)..=Duration::from_secs(3600)).contains(&interval) {
        return Err(AxumError::InvalidConfig {
            field: "governor_replenish_interval",
        });
    }
    if burst.get() > 65_536 {
        return Err(AxumError::InvalidConfig {
            field: "governor_burst",
        });
    }
    Ok(())
}

/// 将 Governor 错误转换为脱敏 HTTP 响应，仅在 429 场景附带保守上界 `Retry-After` 秒数。
fn sanitized_error(error: GovernorError) -> Response<Body> {
    let (status, body, retry) = match error {
        GovernorError::TooManyRequests { wait_time, .. } => (
            StatusCode::TOO_MANY_REQUESTS,
            "rate limit exceeded",
            Some(wait_time.saturating_add(1)),
        ),
        GovernorError::UnableToExtractKey => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "rate limit integration error",
            None,
        ),
        GovernorError::Other { code, .. } => (
            if code.is_client_error() || code.is_server_error() {
                code
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            },
            "rate limit error",
            None,
        ),
    };
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    if let Some(seconds) = retry {
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(seconds));
    }
    response
}

/// 服务运行期间的单一 Governor 后台清理任务守卫（基于 `tokio::time`，零 `futures-timer`）。
pub(crate) struct GovernorCleanupGuard {
    /// 广播停止状态的 watch 发送端。
    stop: Option<WatchSender<bool>>,
    /// 单个后台清理任务句柄。
    handle: Option<JoinHandle<()>>,
}

impl GovernorCleanupGuard {
    /// 当存在已注册限流器时启动单一后台定期清理任务。
    pub(crate) fn start(jobs: &[Arc<dyn Fn() + Send + Sync>]) -> Self {
        if jobs.is_empty() {
            return Self {
                stop: None,
                handle: None,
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
                    _ = time::sleep(CLEANUP_INTERVAL) => {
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
        }
    }

    /// 通知清理任务停止并等待其退出；若任务 panic 则返回 [`AxumError::BackgroundTask`]。
    pub(crate) async fn stop(mut self) -> Result<(), AxumError> {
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
    /// 异常路径无法 `.await`，确保立即广播停止状态让后台任务退出。
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        net::{Ipv4Addr, SocketAddr},
        num::NonZeroU32,
        time::Duration,
    };

    use axum::{
        Router,
        body::{self, Body},
        extract::ConnectInfo,
        http::{HeaderValue, Request, StatusCode, header::RETRY_AFTER},
        routing::get,
    };
    use tower::ServiceExt;
    use tower_governor::errors::GovernorError;

    use super::{sanitized_error, should_shrink};
    use crate::AxumApp;

    #[test]
    fn conditional_shrink_only_triggers_below_quarter_watermark() {
        assert!(!should_shrink(0, 63));
        assert!(!should_shrink(16, 64));
        assert!(should_shrink(15, 64));
        assert!(!should_shrink(250, 1000));
        assert!(should_shrink(249, 1000));
    }

    #[tokio::test]
    async fn fractional_peer_wait_returns_conservative_retry_after() {
        let request = || {
            Request::builder()
                .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 1234))))
                .body(Body::empty())
                .unwrap()
        };
        for (interval_ms, expected) in [(500, "1"), (1900, "2")] {
            let router = AxumApp::from_router(Router::new().route("/", get(|| async { "ok" })))
                .into_server_builder()
                .unwrap()
                .with_governor_peer(Duration::from_millis(interval_ms), NonZeroU32::MIN)
                .unwrap()
                .router;
            let first = router.clone().oneshot(request()).await.unwrap();
            assert_eq!(first.status(), StatusCode::OK);
            let second = router.oneshot(request()).await.unwrap();
            assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(second.headers()[RETRY_AFTER], expected);
            assert_eq!(
                body::to_bytes(second.into_body(), 1024).await.unwrap(),
                "rate limit exceeded"
            );
        }
    }

    #[test]
    fn retry_after_saturates_and_other_errors_are_sanitized() {
        let response = sanitized_error(GovernorError::TooManyRequests {
            wait_time: u64::MAX,
            headers: None,
        });
        assert_eq!(response.headers()[RETRY_AFTER], HeaderValue::from(u64::MAX));

        let other = sanitized_error(GovernorError::Other {
            code: StatusCode::BAD_REQUEST,
            msg: Some("secret-msg".into()),
            headers: None,
        });
        assert_eq!(other.status(), StatusCode::BAD_REQUEST);

        let non_err = sanitized_error(GovernorError::Other {
            code: StatusCode::OK,
            msg: None,
            headers: None,
        });
        assert_eq!(non_err.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn peer_mode_without_connect_info_returns_sanitized_500() {
        let builder = AxumApp::from_router(Router::new().route("/", get(|| async { "ok" })))
            .into_server_builder()
            .unwrap()
            .with_governor_peer(Duration::from_secs(1), NonZeroU32::new(1).unwrap())
            .unwrap();
        let response = builder
            .router
            .oneshot(Request::new(Body::empty()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = body::to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"rate limit integration error");
    }
}
