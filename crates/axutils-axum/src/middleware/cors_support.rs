//! Tower HTTP CORS 有界配置与挂载适配（启用 `tower-http` 后可用）。
//!
//! [`AxumCorsConfig`] 所有字段均已私有化并通过校验型 setter 构造，防止绕过边界检查。

use std::time::Duration;

use axum::http::{HeaderName, HeaderValue, Method};
use tower_http::cors::{Any, CorsLayer};

use crate::{error::AxumError, server::AxumServerBuilder};

/// CORS 列表（origins/methods/headers/expose_headers）允许的最大条目数。
const MAX_CORS_LIST_LEN: usize = 64;
/// CORS 单个 origin 字符串允许的最大字节长度。
const MAX_CORS_ORIGIN_BYTES: usize = 1_024;
/// CORS `Access-Control-Max-Age` 允许的最大缓存时长（1 天）。
const MAX_CORS_AGE: Duration = Duration::from_secs(86_400);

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
    /// 安装全路由 CORS 配置；禁用模式或空 origin 列表不添加多余空壳 layer。
    #[must_use]
    pub fn with_cors(mut self, config: AxumCorsConfig) -> Self {
        if let Some(layer) = config.into_layer() {
            self.router = self.router.layer(layer);
        }
        self
    }
}
