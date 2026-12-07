//! Tower HTTP 配置校验及有序安装；request ID 始终覆盖本模块生成的错误响应。

use super::super::{AxumError, AxumServerBuilder};
#[cfg(feature = "tracing")]
use axum::extract::MatchedPath;
use axum::{
    extract::Request,
    http::{HeaderName, HeaderValue, Method, StatusCode},
    middleware::{Next, from_fn},
    response::{IntoResponse, Response},
};
use std::{any::Any as PanicPayload, time::Duration};
#[cfg(feature = "tracing")]
use tower_http::request_id::RequestId;
use tower_http::{
    catch_panic::CatchPanicLayer,
    cors::{Any, CorsLayer},
    limit::RequestBodyLimitLayer,
    request_id::{MakeRequestId, MakeRequestUuid},
    timeout::TimeoutLayer,
};

/// 内部请求关联 ID 的 header 名；入站值会被移除，响应值由本库覆盖。
const REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");
/// `tower-http` service timeout 的 HTTP 响应状态。
///
/// 需要启用 `axum-tower-http` feature，仅决定
/// [`AxumServerBuilder::with_timeout`] 超时响应的状态码，不改变时限、不产生 I/O，也不会自行
/// 报错。408 表示本服务处理超时；504 只应在调用方明确采用网关语义时使用。
///
/// # Examples
///
/// ```rust
/// # use axutils::axum::*;
/// assert_eq!(
///     AxumTimeoutStatus::default(),
///     AxumTimeoutStatus::RequestTimeout,
/// );
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AxumTimeoutStatus {
    /// 返回 HTTP 408 Request Timeout；这是默认值，表示本服务的 service future 超时。
    #[default]
    RequestTimeout,
    /// 返回 HTTP 504 Gateway Timeout；只适合当前服务确实承担网关角色的场景。
    GatewayTimeout,
}
/// `tower-http` CORS layer 的允许 origin 模式。
///
/// 需要启用 `axum-tower-http` feature。空列表与 `Disabled` 都不会安装
/// CORS layer，绝不会隐式扩大为 `Any`。该值只保存配置，不访问网络、修改全局状态或自行报错；
/// 具体校验由 [`AxumServerBuilder::with_cors`] 执行。
///
/// # Examples
///
/// ```rust
/// # use axutils::axum::*;
/// use axutils::axum::AxumCorsOrigin;
///
/// let origins = AxumCorsOrigin::List(vec![
///     "https://example.com".parse().unwrap(),
/// ]);
/// assert!(matches!(origins, AxumCorsOrigin::List(_)));
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AxumCorsOrigin {
    /// 禁用 CORS；builder 不安装 CORS layer。
    Disabled,
    /// 允许任意 origin；不能与凭据模式组合。
    Any,
    /// 允许给定的 HTTP `Origin` header 值；最多 64 项且每项最多 1,024 字节，空列表表示禁用。
    List(Vec<HeaderValue>),
}
/// 有界的 `tower-http` CORS 配置。
///
/// 需要启用 `axum-tower-http` feature。三个列表分别最多 64 项，origin
/// 列表还限制每项最多 1,024 字节，`max_age` 最多一天；`Any` 不能与 `allow_credentials`
/// 同时使用。默认值禁用 CORS，且所有列表为空。本类型只保存内存配置，不访问网络或修改
/// 全局状态；安装时的无效组合由 [`AxumServerBuilder::with_cors`] 以 `AxumError` 返回。
///
/// # Examples
///
/// ```rust
/// # use axutils::axum::*;
/// use axutils::axum::{AxumCorsConfig, AxumCorsOrigin};
///
/// let config = AxumCorsConfig {
///     origins: AxumCorsOrigin::List(vec!["https://example.com".parse().unwrap()]),
///     methods: vec!["GET".parse().unwrap()],
///     ..AxumCorsConfig::default()
/// };
/// assert_eq!(config.methods.len(), 1);
/// ```
#[derive(Clone, Debug)]
pub struct AxumCorsConfig {
    /// 允许的 origin 模式；`Disabled` 或空 `List` 表示不安装 CORS layer。
    pub origins: AxumCorsOrigin,
    /// `Access-Control-Allow-Methods` 的方法列表；空列表不设置，最多 64 项。
    pub methods: Vec<Method>,
    /// `Access-Control-Allow-Headers` 的 header 名列表；空列表不设置，最多 64 项。
    pub headers: Vec<HeaderName>,
    /// `Access-Control-Expose-Headers` 的 header 名列表；空列表不设置，最多 64 项。
    pub expose_headers: Vec<HeaderName>,
    /// 是否允许凭据；为 `true` 时不能把 `origins` 设为 `Any`。
    pub allow_credentials: bool,
    /// 预检结果的 `Access-Control-Max-Age`；`None` 表示不设置，最大为 86,400 秒。
    pub max_age: Option<Duration>,
}
impl Default for AxumCorsConfig {
    /// 默认不开放任何跨源访问，也不安装 CORS layer。
    fn default() -> Self {
        Self {
            origins: AxumCorsOrigin::Disabled,
            methods: Vec::new(),
            headers: Vec::new(),
            expose_headers: Vec::new(),
            allow_credentials: false,
            max_age: None,
        }
    }
}
impl AxumCorsConfig {
    /// 检查大小与 wildcard/credentials 组合，生成可选 layer，避免 provider panic。
    fn layer(self) -> Result<Option<CorsLayer>, AxumError> {
        // 列表总量和通配符先校验，即使 CORS 被禁用也不接受含混配置。
        if self.methods.len() > 64 || self.headers.len() > 64 || self.expose_headers.len() > 64 {
            return Err(AxumError::InvalidConfig { field: "cors_list" });
        }
        if self.methods.iter().any(|value| value.as_str() == "*") {
            return Err(AxumError::InvalidConfig {
                field: "cors_methods",
            });
        }
        if self.headers.iter().any(|value| value.as_str() == "*") {
            return Err(AxumError::InvalidConfig {
                field: "cors_headers",
            });
        }
        if self
            .expose_headers
            .iter()
            .any(|value| value.as_str() == "*")
        {
            return Err(AxumError::InvalidConfig {
                field: "cors_expose_headers",
            });
        }
        if self
            .max_age
            .is_some_and(|v| v > Duration::from_secs(86_400))
        {
            return Err(AxumError::InvalidConfig {
                field: "cors_max_age",
            });
        }
        // Disabled 或空 origin 列表不安装 layer；显式 Any 也不能隐式允许凭据。
        let mut layer = CorsLayer::new();
        match self.origins {
            AxumCorsOrigin::Disabled => return Ok(None),
            AxumCorsOrigin::Any => {
                if self.allow_credentials {
                    return Err(AxumError::InvalidConfig {
                        field: "cors_credentials",
                    });
                }
                layer = layer.allow_origin(Any)
            }
            AxumCorsOrigin::List(v) => {
                if v.is_empty() {
                    return Ok(None);
                }
                if v.len() > 64
                    || v.iter()
                        .any(|origin| origin.as_bytes() == b"*" || origin.as_bytes().len() > 1_024)
                {
                    return Err(AxumError::InvalidConfig {
                        field: "cors_origins",
                    });
                }
                layer = layer.allow_origin(v)
            }
        }
        // 仅转交调用方明确给定的规则，空集合不会扩大成通配权限。
        if !self.methods.is_empty() {
            layer = layer.allow_methods(self.methods)
        }
        if !self.headers.is_empty() {
            layer = layer.allow_headers(self.headers)
        }
        if !self.expose_headers.is_empty() {
            layer = layer.expose_headers(self.expose_headers)
        }
        if self.allow_credentials {
            layer = layer.allow_credentials(true)
        }
        if let Some(v) = self.max_age {
            layer = layer.max_age(v)
        }
        Ok(Some(layer))
    }
}

impl AxumServerBuilder {
    /// 安装内部 request ID；移除全部入站同名 header 并覆盖 handler 冲突响应值。
    /// # Examples
    /// ```rust
    /// # use axutils::axum::*;
    /// # #[cfg(feature = "axum-tower-http")] {
    /// let _ = AxumApp::new().into_server_builder().with_request_id();
    /// # }
    /// ```
    pub fn with_request_id(mut self) -> Self {
        self.request_id_installed = true;
        self
    }
    /// 安装 1 毫秒..=10 分钟 service timeout；不是连接/header/drain timeout。
    /// # Examples
    /// ```rust
    /// # use axutils::axum::*;
    /// # #[cfg(feature = "axum-tower-http")] {
    /// let _ = AxumApp::new()
    ///     .into_server_builder()
    ///     .with_timeout(
    ///         std::time::Duration::from_secs(1),
    ///         AxumTimeoutStatus::RequestTimeout,
    ///     )
    ///     .unwrap();
    /// # }
    /// ```
    pub fn with_timeout(
        mut self,
        duration: Duration,
        status: AxumTimeoutStatus,
    ) -> Result<Self, AxumError> {
        // 保存最后一次合法预算，最终统一安装以确保 request ID 包裹超时响应。
        if !(Duration::from_millis(1)..=Duration::from_secs(600)).contains(&duration) {
            return Err(AxumError::InvalidConfig {
                field: "service_timeout",
            });
        }
        self.timeout_layer = Some((duration, status));
        Ok(self)
    }
    /// 安装 1 字节..=64 MiB 请求体上限；约束 Content-Length 和流式累计 body。
    /// # Examples
    /// ```rust
    /// # use axutils::axum::*;
    /// # #[cfg(feature = "axum-tower-http")] {
    /// assert!(AxumApp::new()
    ///     .into_server_builder()
    ///     .with_body_limit(0)
    ///     .is_err());
    /// # }
    /// ```
    pub fn with_body_limit(mut self, max_bytes: usize) -> Result<Self, AxumError> {
        // 先校验静态预算；layer 同时限制已声明 Content-Length 和实际读取的流式正文。
        if !(1..=64 * 1024 * 1024).contains(&max_bytes) {
            return Err(AxumError::InvalidConfig {
                field: "max_body_bytes",
            });
        }
        self.router = self.router.layer(RequestBodyLimitLayer::new(max_bytes));
        Ok(self)
    }
    /// 捕获内层 unwind 并返回脱敏 500；不能捕获 abort。该 layer 自身不记录 payload，
    /// 但进程 panic hook 会在捕获前运行，宿主必须安装脱敏 hook，不能把 secret 放入 panic payload。
    /// # Examples
    /// ```rust
    /// # use axutils::axum::*;
    /// # #[cfg(feature = "axum-tower-http")] {
    /// let _ = AxumApp::new().into_server_builder().with_catch_panic();
    /// # }
    /// ```
    pub fn with_catch_panic(mut self) -> Self {
        self.catch_panic_installed = true;
        self
    }
    /// 安装全 Router CORS；Disabled/空列表不安装，wildcard + credentials 返回错误。
    /// # Examples
    /// ```rust
    /// # use axutils::axum::*;
    /// # #[cfg(feature = "axum-tower-http")] {
    /// let _ = AxumApp::new()
    ///     .into_server_builder()
    ///     .with_cors(AxumCorsConfig::default())
    ///     .unwrap();
    /// # }
    /// ```
    pub fn with_cors(mut self, config: AxumCorsConfig) -> Result<Self, AxumError> {
        // 配置先完整转换，禁用模式保留原 Router，不创建空壳 layer。
        if let Some(layer) = config.layer()? {
            self.router = self.router.layer(layer)
        }
        Ok(self)
    }
    /// 按固定内外顺序安装需要协调的 layer，保持调用 builder 方法的顺序无关性。
    pub(in crate::axum) fn finalize_tower_http(mut self) -> Self {
        // 请求经过 request-id → trace → timeout → catch-panic → 原 Router，响应反向。
        if self.catch_panic_installed {
            self.router = self.router.layer(CatchPanicLayer::custom(panic_response));
        }
        if let Some((duration, status)) = self.timeout_layer {
            let code = match status {
                AxumTimeoutStatus::RequestTimeout => StatusCode::REQUEST_TIMEOUT,
                AxumTimeoutStatus::GatewayTimeout => StatusCode::GATEWAY_TIMEOUT,
            };
            self.router = self
                .router
                .layer(TimeoutLayer::with_status_code(code, duration));
        }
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
/// 丢弃 unwind payload，仅记录固定分类并保留 tower-http 默认 500 响应的媒体类型和正文。
fn panic_response(_: Box<dyn PanicPayload + Send>) -> Response {
    tracing::error!(target: "axutils::axum", error_kind = "service_panic", "service panicked");
    (StatusCode::INTERNAL_SERVER_ERROR, "Service panicked").into_response()
}

/// 为本次请求生成内部 ID，并强制让 handler 与最终响应使用同一个值。
async fn force_request_id(mut request: Request, next: Next) -> Response {
    let mut maker = MakeRequestUuid;
    let id = maker
        .make_request_id(&request)
        .expect("MakeRequestUuid always produces a valid header");
    // HeaderMap::insert 会移除该 header 名的全部旧值并写入唯一新值，避免客户端伪造多值。
    request
        .headers_mut()
        .insert(REQUEST_ID, id.header_value().clone());
    request.extensions_mut().insert(id.clone());
    // 扩展供 trace 读取；响应无论来自 handler、timeout 还是 panic layer，都覆盖冲突值。
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(REQUEST_ID, id.into_header_value());
    response
}

#[cfg(feature = "tracing")]
impl AxumServerBuilder {
    /// 安装脱敏 trace 并确保内部 request ID；只记录 method/matched route/status/latency/ID。
    /// # Examples
    /// ```rust
    /// # use axutils::axum::*;
    /// # #[cfg(all(feature = "axum-tower-http", feature = "tracing"))] {
    /// let _ = AxumApp::new().into_server_builder().with_http_trace();
    /// # }
    /// ```
    pub fn with_http_trace(mut self) -> Self {
        self.request_id_installed = true;
        self.http_trace_installed = true;
        self
    }
}
#[cfg(feature = "tracing")]
/// 记录 HTTP 方法、已匹配路由、内部 ID 和结果指标，不记录 URI 查询、header 或正文。
async fn trace_request(request: Request, next: Next) -> Response {
    use std::time::Instant;
    // 在移动 request 前克隆引用计数的路由与 ID 句柄，避免每请求分配 String。
    let method = request.method().clone();
    let matched_path = request.extensions().get::<MatchedPath>().cloned();
    let request_id = request.extensions().get::<RequestId>().cloned();
    // 只有 service future 完成才记录响应指标；取消不产生完成事件。
    let start = Instant::now();
    let response = next.run(request).await;
    let route = matched_path
        .as_ref()
        .map_or("<unmatched>", MatchedPath::as_str);
    let request_id = request_id
        .as_ref()
        .and_then(|id| id.header_value().to_str().ok())
        .unwrap_or("<missing>");
    tracing::info!(target:"axutils::axum",method=%method,matched_route=%route,request_id,status=response.status().as_u16(),latency_micros=start.elapsed().as_micros(),"http request completed");
    response
}
