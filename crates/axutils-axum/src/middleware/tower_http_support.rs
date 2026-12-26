//! Tower HTTP 安全限额、CORS、RequestId、CatchPanic 与脱敏 Trace 适配（启用 `tower-http` 后可用）。
//!
//! [`AxumCorsConfig`] 所有字段均已私有化并通过校验型 setter 构造，防止绕过边界检查。

use std::{any::Any as PanicPayload, time::Duration};

#[cfg(feature = "tracing")]
use axum::extract::MatchedPath;
use axum::{
    extract::Request,
    http::{HeaderName, HeaderValue, Method, StatusCode},
    middleware::{Next, from_fn},
    response::{IntoResponse, Response},
};
#[cfg(feature = "tracing")]
use axutils_core::telemetry::{elapsed_ms, maybe_start_timer};
#[cfg(feature = "tracing")]
use tower_http::request_id::RequestId;
use tower_http::{
    catch_panic::CatchPanicLayer,
    cors::{Any, CorsLayer},
    limit::RequestBodyLimitLayer,
    request_id::{MakeRequestId, MakeRequestUuid},
    timeout::TimeoutLayer,
};

use crate::{
    config::{MAX_BODY_BYTES, MAX_DURATION, MIN_DURATION},
    error::AxumError,
    server::AxumServerBuilder,
};

/// 内部请求关联 ID 的 HTTP header 名；入站伪造值会被清除，响应值始终由本层覆盖。
const REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// CORS 列表（origins/methods/headers/expose_headers）允许的最大条目数。
const MAX_CORS_LIST_LEN: usize = 64;
/// CORS 单个 origin 字符串允许的最大字节长度。
const MAX_CORS_ORIGIN_BYTES: usize = 1_024;
/// CORS `Access-Control-Max-Age` 允许的最大缓存时长（1 天）。
const MAX_CORS_AGE: Duration = Duration::from_secs(86_400);

/// 服务超时响应使用的 HTTP 状态码。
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

/// CORS 允许的 `Origin` 模式。
///
/// `Disabled` 与空 `List` 均表示不安装 CORS layer，绝不隐式扩大为 `Any`。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CorsOrigin {
    /// 禁用 CORS，不安装任何 CORS layer。
    Disabled,
    /// 允许任意 `Origin`（禁止与 `allow_credentials = true` 同时使用）。
    Any,
    /// 允许指定的 `Origin` 列表（最多 64 项，每项最多 1,024 字节且禁止 `*`）。
    List(Vec<HeaderValue>),
}

/// 全私有字段的有界 CORS 配置。
///
/// 所有字段均通过校验型 builder 方法设置，防止构造出通配符 + 凭据冲突或超长列表。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AxumCorsConfig {
    /// 允许的 `Origin` 模式。
    origins: CorsOrigin,
    /// 允许的 HTTP 方法列表（最多 64 项，禁止 `*`）。
    methods: Vec<Method>,
    /// 允许的请求头名称列表（最多 64 项，禁止 `*`）。
    headers: Vec<HeaderName>,
    /// 暴露给浏览器的响应头名称列表（最多 64 项，禁止 `*`）。
    expose_headers: Vec<HeaderName>,
    /// 是否允许携带跨源凭据。
    allow_credentials: bool,
    /// 预检请求缓存时间（最多 86,400 秒）。
    max_age: Option<Duration>,
}

impl Default for AxumCorsConfig {
    /// 默认禁用 CORS，所有列表为空。
    fn default() -> Self {
        Self {
            origins: CorsOrigin::Disabled,
            methods: Vec::new(),
            headers: Vec::new(),
            expose_headers: Vec::new(),
            allow_credentials: false,
            max_age: None,
        }
    }
}

impl AxumCorsConfig {
    /// 创建默认禁用的 CORS 配置。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置允许的 `Origin` 模式并立即校验长度、通配符与凭据组合冲突。
    ///
    /// # Errors
    ///
    /// - `CorsOrigin::Any` 且已开启 `allow_credentials` 返回 `cors_credentials`；
    /// - `CorsOrigin::List` 超过 64 项、包含 `*` 或单项超过 1,024 字节返回 `cors_origins`。
    pub fn with_origins(mut self, origins: CorsOrigin) -> Result<Self, AxumError> {
        match &origins {
            CorsOrigin::Disabled => {}
            CorsOrigin::Any => {
                if self.allow_credentials {
                    return Err(AxumError::InvalidConfig {
                        field: "cors_credentials",
                    });
                }
            }
            CorsOrigin::List(values) => {
                if values.len() > MAX_CORS_LIST_LEN
                    || values.iter().any(|origin| {
                        origin.as_bytes() == b"*" || origin.as_bytes().len() > MAX_CORS_ORIGIN_BYTES
                    })
                {
                    return Err(AxumError::InvalidConfig {
                        field: "cors_origins",
                    });
                }
            }
        }
        self.origins = origins;
        Ok(self)
    }

    /// 设置允许的 HTTP 方法列表（最多 64 项，禁止 `*`）。
    ///
    /// # Errors
    ///
    /// 超长返回 `cors_list`；包含 `*` 返回 `cors_methods`。
    pub fn with_methods(mut self, methods: Vec<Method>) -> Result<Self, AxumError> {
        if methods.len() > MAX_CORS_LIST_LEN {
            return Err(AxumError::InvalidConfig { field: "cors_list" });
        }
        if methods.iter().any(|value| value.as_str() == "*") {
            return Err(AxumError::InvalidConfig {
                field: "cors_methods",
            });
        }
        self.methods = methods;
        Ok(self)
    }

    /// 设置允许的请求头名称列表（最多 64 项，禁止 `*`）。
    ///
    /// # Errors
    ///
    /// 超长返回 `cors_list`；包含 `*` 返回 `cors_headers`。
    pub fn with_headers(mut self, headers: Vec<HeaderName>) -> Result<Self, AxumError> {
        if headers.len() > MAX_CORS_LIST_LEN {
            return Err(AxumError::InvalidConfig { field: "cors_list" });
        }
        if headers.iter().any(|value| value.as_str() == "*") {
            return Err(AxumError::InvalidConfig {
                field: "cors_headers",
            });
        }
        self.headers = headers;
        Ok(self)
    }

    /// 设置暴露给前端的响应头名称列表（最多 64 项，禁止 `*`）。
    ///
    /// # Errors
    ///
    /// 超长返回 `cors_list`；包含 `*` 返回 `cors_expose_headers`。
    pub fn with_expose_headers(
        mut self,
        expose_headers: Vec<HeaderName>,
    ) -> Result<Self, AxumError> {
        if expose_headers.len() > MAX_CORS_LIST_LEN {
            return Err(AxumError::InvalidConfig { field: "cors_list" });
        }
        if expose_headers.iter().any(|value| value.as_str() == "*") {
            return Err(AxumError::InvalidConfig {
                field: "cors_expose_headers",
            });
        }
        self.expose_headers = expose_headers;
        Ok(self)
    }

    /// 设置是否允许携带凭据；禁止与 [`CorsOrigin::Any`] 同时开启。
    ///
    /// # Errors
    ///
    /// 当前 `origins` 为 [`CorsOrigin::Any`] 且 `allow == true` 时返回 `cors_credentials`。
    pub fn with_allow_credentials(mut self, allow: bool) -> Result<Self, AxumError> {
        if allow && matches!(self.origins, CorsOrigin::Any) {
            return Err(AxumError::InvalidConfig {
                field: "cors_credentials",
            });
        }
        self.allow_credentials = allow;
        Ok(self)
    }

    /// 设置预检结果缓存时长（最大 86,400 秒）。
    ///
    /// # Errors
    ///
    /// 超过 86,400 秒时返回 `cors_max_age`。
    pub fn with_max_age(mut self, max_age: Duration) -> Result<Self, AxumError> {
        if max_age > MAX_CORS_AGE {
            return Err(AxumError::InvalidConfig {
                field: "cors_max_age",
            });
        }
        self.max_age = Some(max_age);
        Ok(self)
    }

    /// 返回当前 `Origin` 模式。
    #[must_use]
    pub const fn origins(&self) -> &CorsOrigin {
        &self.origins
    }

    /// 返回允许的 HTTP 方法切片。
    #[must_use]
    pub fn methods(&self) -> &[Method] {
        &self.methods
    }

    /// 返回允许的请求头名称切片。
    #[must_use]
    pub fn headers(&self) -> &[HeaderName] {
        &self.headers
    }

    /// 返回暴露的响应头名称切片。
    #[must_use]
    pub fn expose_headers(&self) -> &[HeaderName] {
        &self.expose_headers
    }

    /// 返回是否允许跨源凭据。
    #[must_use]
    pub const fn allow_credentials(&self) -> bool {
        self.allow_credentials
    }

    /// 返回预检结果缓存时长配置。
    #[must_use]
    pub const fn max_age(&self) -> Option<Duration> {
        self.max_age
    }

    /// 将已校验的配置转换为可选的 [`CorsLayer`]；禁用或空列表返回 `None`。
    fn into_layer(self) -> Option<CorsLayer> {
        let mut layer = CorsLayer::new();
        match self.origins {
            CorsOrigin::Disabled => return None,
            CorsOrigin::Any => layer = layer.allow_origin(Any),
            CorsOrigin::List(values) => {
                if values.is_empty() {
                    return None;
                }
                layer = layer.allow_origin(values);
            }
        }
        if !self.methods.is_empty() {
            layer = layer.allow_methods(self.methods);
        }
        if !self.headers.is_empty() {
            layer = layer.allow_headers(self.headers);
        }
        if !self.expose_headers.is_empty() {
            layer = layer.expose_headers(self.expose_headers);
        }
        if self.allow_credentials {
            layer = layer.allow_credentials(true);
        }
        if let Some(age) = self.max_age {
            layer = layer.max_age(age);
        }
        Some(layer)
    }
}

impl AxumServerBuilder {
    /// 启用内部 RequestId 生成与透传；入站同名 header 会被清除，响应头始终覆盖为内部 ID。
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

    /// 安装全路由 CORS 配置；禁用模式或空 origin 列表不添加多余空壳 layer。
    #[must_use]
    pub fn with_cors(mut self, config: AxumCorsConfig) -> Self {
        if let Some(layer) = config.into_layer() {
            self.router = self.router.layer(layer);
        }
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

/// 生成内部 UUID 请求 ID，移除所有入站伪造值并在响应返回时强制写入同一值。
async fn force_request_id(mut request: Request, next: Next) -> Response {
    let mut maker = MakeRequestUuid;
    let id = maker
        .make_request_id(&request)
        .expect("MakeRequestUuid always produces a valid header");
    request
        .headers_mut()
        .insert(REQUEST_ID, id.header_value().clone());
    request.extensions_mut().insert(id.clone());
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(REQUEST_ID, id.into_header_value());
    response
}

#[cfg(feature = "tracing")]
impl AxumServerBuilder {
    /// 启用脱敏 HTTP 请求跟踪并自动开启内部 RequestId；仅记录方法、匹配路由、状态码、耗时与 ID。
    #[cfg_attr(docsrs, doc(cfg(all(feature = "tower-http", feature = "tracing"))))]
    #[must_use]
    pub fn with_http_trace(mut self) -> Self {
        self.request_id_installed = true;
        self.http_trace_installed = true;
        self
    }
}

/// 记录脱敏 HTTP 完成事件（方法、已匹配路由模板、请求 ID、状态码与耗时毫秒），绝不记录查询串、头或正文。
#[cfg(feature = "tracing")]
async fn trace_request(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let matched_path = request.extensions().get::<MatchedPath>().cloned();
    let request_id = request.extensions().get::<RequestId>().cloned();
    let started = maybe_start_timer!("axutils::axum", tracing::Level::INFO);
    let response = next.run(request).await;
    let route = matched_path
        .as_ref()
        .map_or("<unmatched>", MatchedPath::as_str);
    let request_id = request_id
        .as_ref()
        .and_then(|id| id.header_value().to_str().ok())
        .unwrap_or("<missing>");
    tracing::info!(
        target: "axutils::axum",
        method = %method,
        matched_route = %route,
        request_id,
        status = response.status().as_u16(),
        duration_ms = elapsed_ms(started),
        "http request completed"
    );
    response
}
