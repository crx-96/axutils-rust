//! Tower HTTP 安全限额、RequestId、CatchPanic 与脱敏 Trace 适配（启用 `tower-http` 后可用）。

use std::{any::Any as PanicPayload, time::Duration};

#[cfg(feature = "tracing")]
use axum::extract::MatchedPath;
use axum::{
    extract::Request,
    http::{HeaderName, Request as HttpRequest, StatusCode},
    middleware::{Next, from_fn},
    response::{IntoResponse, Response},
};
#[cfg(feature = "tracing")]
use axutils_core::telemetry::{elapsed_ms, maybe_start_timer};
use tower_http::{
    catch_panic::CatchPanicLayer,
    limit::RequestBodyLimitLayer,
    request_id::{MakeRequestId, MakeRequestUuid, RequestId},
    timeout::TimeoutLayer,
};
#[cfg(feature = "tracing")]
use tracing::Instrument;

use crate::{
    config::{MAX_BODY_BYTES, MAX_DURATION, MIN_DURATION},
    error::AxumError,
    middleware::TimeoutStatus,
    server::AxumServerBuilder,
};

/// 内部请求关联 ID 的 HTTP header 名；入站伪造值会被清除，响应值始终由本层覆盖。
const REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

impl AxumServerBuilder {
    /// 启用内部 RequestId 生成与透传；入站同名 header 会被清除，响应头始终覆盖为内部 ID。
    ///
    /// 启用 `tracing` feature 后，本层还会以 `target = "axutils::axum"`、`ERROR` 级别的
    /// `http_request` Span 包裹整条下游请求链路（含 `http_trace`、并发限制、超时、
    /// `catch_panic`、请求体限额、限流、内层中间件、handler 与 SQLx 等下游事件），
    /// 仅记录脱敏的 `request_id` 字段，不记录查询串、请求头或正文：
    ///
    /// - Span 采用 `ERROR` 级别，因此即使 `EnvFilter` 仅放行 `error`（或
    ///   `error,sqlx::query=debug`），下游日志仍能稳定附带 `request_id`；在默认
    ///   `FmtSpan::NONE` 下不会因 Span 本身额外输出空事件日志；
    /// - 若全局过滤默认设为 `off`（例如 `off,my_app=error`），需显式添加
    ///   `axutils::axum=error` 以保持 Span 透传；如需关闭则配置 `axutils::axum=off`；
    /// - 在 handler 内通过 `tokio::spawn` 派生的脱离请求异步任务不会自动继承当前 Span，
    ///   需自行调用 `tracing::Instrument::in_current_span` 显式透传。
    #[must_use]
    pub fn with_request_id(mut self) -> Self {
        self.request_id_installed = true;
        self
    }

    /// 显式设置 service future 超时时长与响应状态码（优先于 [`crate::AxumConfig`]）。
    ///
    /// # Errors
    ///
    /// 时长小于 1 毫秒或大于 10 分钟时返回 `AxumError::InvalidConfig { field: "service_timeout" }`。
    pub fn with_timeout(
        mut self,
        duration: Duration,
        status: TimeoutStatus,
    ) -> Result<Self, AxumError> {
        if !(MIN_DURATION..=MAX_DURATION).contains(&duration) {
            return Err(AxumError::InvalidConfig {
                field: "service_timeout",
            });
        }
        self.timeout_override = Some((duration, status));
        Ok(self)
    }

    /// 显式设置单次请求体最大字节数（范围 `1..=64 MiB`，优先于 [`crate::AxumConfig`]）。
    ///
    /// # Errors
    ///
    /// 字节数为 `0` 或大于 64 MiB 时返回 `AxumError::InvalidConfig { field: "max_body_bytes" }`。
    pub fn with_body_limit(mut self, max_bytes: usize) -> Result<Self, AxumError> {
        if !(1..=MAX_BODY_BYTES).contains(&max_bytes) {
            return Err(AxumError::InvalidConfig {
                field: "max_body_bytes",
            });
        }
        self.body_limit_override = Some(max_bytes);
        Ok(self)
    }

    /// 启用 panic 捕获，将内层 unwind 转换为脱敏 HTTP 500 响应（不暴露 panic payload）。
    #[must_use]
    pub fn with_catch_panic(mut self) -> Self {
        self.catch_panic_installed = true;
        self
    }

    /// 在 [`Self::build`] 内层挂载 `body_limit`、`catch_panic` 与 `timeout`。
    pub(crate) fn finalize_inner_tower_http(mut self) -> Self {
        let body_limit = self
            .body_limit_override
            .unwrap_or_else(|| self.config.max_body_bytes());
        self.router = self.router.layer(RequestBodyLimitLayer::new(body_limit));

        if self.catch_panic_installed {
            self.router = self.router.layer(CatchPanicLayer::custom(panic_response));
        }

        let (duration, status) = self
            .timeout_override
            .unwrap_or_else(|| (self.config.service_timeout(), self.config.timeout_status()));
        let code = match status {
            TimeoutStatus::RequestTimeout => StatusCode::REQUEST_TIMEOUT,
            TimeoutStatus::GatewayTimeout => StatusCode::GATEWAY_TIMEOUT,
        };
        self.router = self
            .router
            .layer(TimeoutLayer::with_status_code(code, duration));
        self
    }

    /// 在 [`Self::build`] 最外层挂载 `http_trace` 与 `request_id`，确保所有错误响应均携带 ID。
    pub(crate) fn finalize_outer_tower_http(mut self) -> Self {
        #[cfg(feature = "tracing")]
        if self.http_trace_installed {
            self.router = self.router.layer(from_fn(trace_request));
        }
        if self.request_id_installed {
            self.router = self.router.layer(from_fn(force_request_id));
        }
        self
    }
}

/// 丢弃 unwind payload，返回脱敏 HTTP 500；启用 `tracing` 时记录固定分类错误事件。
fn panic_response(_: Box<dyn PanicPayload + Send>) -> Response {
    #[cfg(feature = "tracing")]
    tracing::error!(
        target: "axutils::axum",
        error_kind = "service_panic",
        "service panicked"
    );
    (StatusCode::INTERNAL_SERVER_ERROR, "Service panicked").into_response()
}

/// 从请求扩展中读取由 [`AxumServerBuilder::with_request_id`] 注入的当前请求关联 ID。
///
/// 使业务 handler 与错误转换层无需直接引入 `tower-http` 即可安全获取当前请求 ID；
/// 若未挂载 RequestId 层或头值非合法 ASCII/UTF-8，则返回 `None`。
#[must_use]
pub fn request_id<B>(request: &HttpRequest<B>) -> Option<&str> {
    request
        .extensions()
        .get::<RequestId>()
        .and_then(|id| id.header_value().to_str().ok())
}

/// 生成内部 UUID 请求 ID，移除所有入站伪造值并在响应返回时强制写入同一值；
/// 启用 `tracing` 时以请求级 Span 包裹下游链路，使全链路事件自动携带 `request_id`。
async fn force_request_id(mut request: Request, next: Next) -> Response {
    let mut maker = MakeRequestUuid;
    let id = maker
        .make_request_id(&request)
        .expect("MakeRequestUuid always produces a valid header");
    request
        .headers_mut()
        .insert(REQUEST_ID, id.header_value().clone());
    request.extensions_mut().insert(id.clone());

    #[cfg(feature = "tracing")]
    let mut response = {
        // 使用 `ERROR` 级别而非 `INFO`，确保 `EnvFilter` 设为 `error` 时 Span 仍处于激活状态，
        // 避免下游 `error!` 或慢 SQL 日志丢失 `request_id`；默认 `FmtSpan::NONE` 下无多余空日志。
        let request_id = id.header_value().to_str().unwrap_or("<invalid>");
        let span = tracing::error_span!(
            target: "axutils::axum",
            "http_request",
            request_id,
        );
        next.run(request).instrument(span).await
    };
    #[cfg(not(feature = "tracing"))]
    let mut response = next.run(request).await;

    response
        .headers_mut()
        .insert(REQUEST_ID, id.into_header_value());
    response
}

#[cfg(feature = "tracing")]
impl AxumServerBuilder {
    /// 启用脱敏 HTTP 请求跟踪并自动开启内部 RequestId；完成事件记录方法、匹配路由、状态码与耗时，
    /// `request_id` 由最外层 `http_request` Span 统一透传（不重复输出同名事件字段）。
    #[cfg_attr(docsrs, doc(cfg(all(feature = "tower-http", feature = "tracing"))))]
    #[must_use]
    pub fn with_http_trace(mut self) -> Self {
        self.request_id_installed = true;
        self.http_trace_installed = true;
        self
    }
}

/// 记录脱敏 HTTP 完成事件（方法、已匹配路由模板、状态码与耗时毫秒），绝不记录查询串、头或正文。
///
/// 本层仅在 `with_http_trace()` 开启时挂载，且总位于 `force_request_id` 的同 target
/// `ERROR` 级 `http_request` Span 内部，因此不再在事件中重复附加 `request_id` 字段。
#[cfg(feature = "tracing")]
async fn trace_request(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let matched_path = request.extensions().get::<MatchedPath>().cloned();
    let started = maybe_start_timer!("axutils::axum", tracing::Level::INFO);
    let response = next.run(request).await;
    let route = matched_path
        .as_ref()
        .map_or("<unmatched>", MatchedPath::as_str);
    tracing::info!(
        target: "axutils::axum",
        method = %method,
        matched_route = %route,
        status = response.status().as_u16(),
        duration_ms = elapsed_ms(started),
        "http request completed"
    );
    response
}
