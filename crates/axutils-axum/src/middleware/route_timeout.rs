//! 默认特性可用的路由级超时 Layer（[`RouteTimeoutLayer`]）与正文替换保头辅助。

use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    http::{HeaderMap, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use tokio::time;
use tower::{Layer, Service};

use crate::{
    config::{MAX_DURATION, MIN_DURATION},
    error::AxumError,
};

/// 服务或路由超时响应使用的 HTTP 状态码。
///
/// - [`Self::RequestTimeout`]（默认）：HTTP 408 Request Timeout；
/// - [`Self::GatewayTimeout`]：HTTP 504 Gateway Timeout，仅适合承担网关语义的服务。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TimeoutStatus {
    /// 返回 HTTP 408 Request Timeout（默认）。
    #[default]
    RequestTimeout,
    /// 返回 HTTP 504 Gateway Timeout。
    GatewayTimeout,
}

impl TimeoutStatus {
    /// 转换为对应的 HTTP 状态码。
    #[must_use]
    pub const fn as_status_code(self) -> StatusCode {
        match self {
            Self::RequestTimeout => StatusCode::REQUEST_TIMEOUT,
            Self::GatewayTimeout => StatusCode::GATEWAY_TIMEOUT,
        }
    }
}

/// 面向单条或分组路由的可组合超时 [`Layer`]（零额外第三方依赖）。
///
/// 超时后立即 drop 内层请求 future 以取消在途计算，并返回由 [`TimeoutStatus`] 指定的
/// 脱敏空正文 HTTP 408 / 504 响应。兼容 `Router::layer`、`Router::route_layer` 与
/// [`crate::AxumApp::with_layer`]。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RouteTimeoutLayer {
    /// 单次请求超时预算。
    timeout: Duration,
    /// 超时返回状态码。
    status: TimeoutStatus,
}

impl RouteTimeoutLayer {
    /// 返回配置的超时预算时长。
    #[must_use]
    pub const fn timeout(&self) -> Duration {
        self.timeout
    }

    /// 返回配置的超时响应状态码。
    #[must_use]
    pub const fn status(&self) -> TimeoutStatus {
        self.status
    }
}

/// 构造经过范围校验（`1ms..=10min`）的路由级超时 [`RouteTimeoutLayer`]。
///
/// # Errors
///
/// `timeout` 越界时返回 `AxumError::InvalidConfig { field: "route_timeout" }`。
pub fn route_timeout_layer(
    timeout: Duration,
    status: TimeoutStatus,
) -> Result<RouteTimeoutLayer, AxumError> {
    if !(MIN_DURATION..=MAX_DURATION).contains(&timeout) {
        return Err(AxumError::InvalidConfig {
            field: "route_timeout",
        });
    }
    Ok(RouteTimeoutLayer { timeout, status })
}

impl<S> Layer<S> for RouteTimeoutLayer {
    type Service = RouteTimeoutService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RouteTimeoutService {
            inner,
            timeout: self.timeout,
            status: self.status,
        }
    }
}

/// [`RouteTimeoutLayer`] 包装后的实际 Tower 服务实现。
#[derive(Clone, Debug)]
pub struct RouteTimeoutService<S> {
    /// 被包装的内层服务。
    inner: S,
    /// 单次请求超时预算。
    timeout: Duration,
    /// 超时返回状态码。
    status: TimeoutStatus,
}

impl<S, B> Service<Request<B>> for RouteTimeoutService<S>
where
    S: Service<Request<B>, Response = Response>,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        let timeout = self.timeout;
        let status = self.status.as_status_code();
        let future = self.inner.call(request);
        Box::pin(async move {
            match time::timeout(timeout, future).await {
                Ok(result) => result,
                Err(_) => Ok(status.into_response()),
            }
        })
    }
}

/// 替换 HTTP 响应正文后保留非正文协议头（如多值 `Vary`、`Set-Cookie`、`Retry-After`）。
///
/// 过滤 `content-type`、`content-length`、`content-encoding` 与 `transfer-encoding` 四个
/// 绑定旧正文表示的头字段，其余头全部通过 `append` 保留到 `target`。
pub fn preserve_headers_after_body_replacement(source: HeaderMap, target: &mut HeaderMap) {
    // HeaderMap::into_iter 对同名多值头的后续值产生 None 键，跟踪 last_name 可零拷贝保留全部值。
    let mut last_name = None;
    for (name, value) in source {
        if let Some(header_name) = name {
            last_name = Some(header_name);
        }
        let Some(ref current_name) = last_name else {
            continue;
        };
        if matches!(
            *current_name,
            header::CONTENT_ENCODING
                | header::CONTENT_LENGTH
                | header::CONTENT_TYPE
                | header::TRANSFER_ENCODING
        ) {
            continue;
        }
        target.append(current_name.clone(), value);
    }
}
