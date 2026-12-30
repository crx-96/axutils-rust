//! Governor 客户端 IP 提取策略、类型擦除限流探针与脱敏错误响应转换。

use std::{
    convert::Infallible,
    future::{Future, Ready, ready},
    net::IpAddr,
    num::NonZeroU32,
    pin::pin,
    task::{Context, Poll, Waker},
    time::Duration,
};

use axum::{
    body::Body,
    http::{HeaderValue, Request, Response, StatusCode, header::RETRY_AFTER},
};
use tower::Service;
use tower_governor::{
    errors::GovernorError,
    key_extractor::{KeyExtractor, PeerIpKeyExtractor, SmartIpKeyExtractor},
};

use crate::error::AxumError;

/// 限流器客户端 IP 提取来源策略。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum IpSource {
    /// 仅信任底层 TCP 连接 `ConnectInfo<SocketAddr>` 中的真实 peer IP。
    Peer,
    /// 优先从转发头（`Forwarded` / `X-Forwarded-For` / `X-Real-IP`）提取客户端 IP，
    /// 缺失时回退到 TCP peer IP。仅在可信入口代理已清洗客户端伪造转发头的前提下使用。
    ForwardedHeadersUnchecked,
}

/// 按 [`IpSource`] 提取客户端 IP 的限流键提取器。
///
/// 同时提供同步辅助方法 [`Self::extract_ip`]（脱敏返回 [`AxumError::ClientIpUnavailable`]）
/// 与 [`KeyExtractor`] 实现，便于业务审计与限流共享同一 IP 来源策略。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct ConfiguredIpKeyExtractor {
    /// 客户端 IP 提取策略。
    source: IpSource,
}

impl ConfiguredIpKeyExtractor {
    /// 使用指定的 [`IpSource`] 创建客户端 IP 提取器。
    #[must_use]
    pub const fn new(source: IpSource) -> Self {
        Self { source }
    }

    /// 返回当前配置的客户端 IP 提取策略。
    #[must_use]
    pub const fn source(&self) -> IpSource {
        self.source
    }

    /// 按当前 [`IpSource`] 从 HTTP 请求提取客户端 IP。
    ///
    /// # Errors
    ///
    /// 请求缺少有效 peer `ConnectInfo` 或转发头无效时返回 [`AxumError::ClientIpUnavailable`]。
    pub fn extract_ip<B>(&self, request: &Request<B>) -> Result<IpAddr, AxumError> {
        self.extract(request)
            .map_err(|_| AxumError::ClientIpUnavailable)
    }
}

impl KeyExtractor for ConfiguredIpKeyExtractor {
    type Key = IpAddr;

    fn extract<T>(&self, req: &Request<T>) -> Result<Self::Key, GovernorError> {
        match self.source {
            IpSource::Peer => PeerIpKeyExtractor.extract(req),
            IpSource::ForwardedHeadersUnchecked => SmartIpKeyExtractor.extract(req),
        }
    }
}

/// 内部探测请求扩展：传递已由 [`ConfiguredIpKeyExtractor`] 提取完成的客户端 IP。
#[derive(Clone, Copy)]
struct ExtractedIp(IpAddr);

/// 内部放行响应标记：用于区分底层 `tower_governor` 放行响应与拒绝响应。
#[derive(Clone, Copy)]
struct AllowedMarker;

/// 从探测请求扩展读取预提取 IP 的内部 `KeyExtractor`。
#[derive(Clone, Copy)]
pub(crate) struct PreExtractedIpKeyExtractor;

impl KeyExtractor for PreExtractedIpKeyExtractor {
    type Key = IpAddr;

    fn extract<T>(&self, req: &Request<T>) -> Result<Self::Key, GovernorError> {
        req.extensions()
            .get::<ExtractedIp>()
            .map(|ip| ip.0)
            .ok_or(GovernorError::UnableToExtractKey)
    }
}

/// 始终立即放行并写入 [`AllowedMarker`] 的内部零开销探针服务。
#[derive(Clone, Copy)]
pub(crate) struct AllowProbeService;

impl Service<Request<()>> for AllowProbeService {
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = Ready<Result<Response<Body>, Infallible>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _req: Request<()>) -> Self::Future {
        let mut response = Response::new(Body::empty());
        response.extensions_mut().insert(AllowedMarker);
        ready(Ok(response))
    }
}

/// 擦除底层 `tower_governor` 内部中间件泛型参数后的同步限流判定接口。
pub(crate) trait RateLimitChecker: Send + Sync {
    /// 判定给定客户端 IP 是否受限；放行返回 `None`，受限返回脱敏 HTTP 响应。
    fn check(&self, ip: IpAddr) -> Option<Response<Body>>;
}

/// 基于 `tower_governor::Governor` 包装的同步限流判定器。
pub(crate) struct GovernorRateLimitChecker<S> {
    /// 绑定到 [`AllowProbeService`] 的 `tower_governor` 服务模板。
    pub(crate) service: S,
}

impl<S> RateLimitChecker for GovernorRateLimitChecker<S>
where
    S: Service<Request<()>, Response = Response<Body>, Error = Infallible>
        + Clone
        + Send
        + Sync
        + 'static,
{
    fn check(&self, ip: IpAddr) -> Option<Response<Body>> {
        let mut service = self.service.clone();
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let _ = service.poll_ready(&mut cx);
        let mut probe = Request::new(());
        probe.extensions_mut().insert(ExtractedIp(ip));
        let mut fut = pin!(service.call(probe));
        // 底层限流桶检查与 AllowProbeService 均为纯内存同步操作，首次 poll 必然就绪。
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(Ok(response)) => {
                if response.extensions().get::<AllowedMarker>().is_some() {
                    None
                } else {
                    Some(response)
                }
            }
            Poll::Ready(Err(never)) => match never {},
            Poll::Pending => Some(sanitized_error(GovernorError::Other {
                code: StatusCode::INTERNAL_SERVER_ERROR,
                msg: None,
                headers: None,
            })),
        }
    }
}

/// 校验限流补充周期与突发配额边界。
pub(crate) fn validate_governor(interval: Duration, burst: NonZeroU32) -> Result<(), AxumError> {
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
pub(crate) fn sanitized_error(error: GovernorError) -> Response<Body> {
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

#[cfg(test)]
mod tests {
    use axum::http::{HeaderValue, StatusCode, header::RETRY_AFTER};
    use tower_governor::errors::GovernorError;

    use super::sanitized_error;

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
}
