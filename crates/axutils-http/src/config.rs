//! HTTP 客户端不可变配置（[`HttpConfig`]）与建造者（[`HttpConfigBuilder`]）。

use std::{fmt, time::Duration};

use url::Url;

use crate::{
    deduplication::DeduplicationPolicy, error::HttpError, headers::HttpHeaders, request,
    retry::RetryPolicy,
};

/// 请求体或响应体允许配置的绝对字节上限（16 MiB）。
const MAX_REQUEST_OR_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// 允许配置的最大受控重定向跳数上限。
const MAX_REDIRECTS_LIMIT: usize = 10;
/// 单份自定义根 CA PEM 允许的最大字节数（256 KiB）。
const MAX_ROOT_CA_PEM_BYTES: usize = 256 * 1024;
/// 最多允许附加的自定义根 CA 证书总数。
const MAX_ROOT_CA_CERTS: usize = 32;

/// HTTP 客户端不可变实例级配置。
///
/// 同步 [`crate::HttpClient`] 与异步 [`crate::AsyncHttpClient`] 共享同一配置类型。
/// `Debug` 输出已全链路脱敏：仅展示 `base_url` 与自定义根 CA 的配置状态/数量，绝不泄露 URL、
/// Header 内容或证书原文。
#[derive(Clone, Eq, PartialEq)]
pub struct HttpConfig {
    /// 用于解析相对路径的可选 HTTP(S) 基地址；`None` 时仅接受绝对 URL。
    base_url: Option<Url>,
    /// 客户端默认请求头集合；跨源请求时自动剥离其中敏感头。
    default_headers: HttpHeaders,
    /// 单次调用总时间预算（含重试与退避），默认 30 秒。
    request_timeout: Duration,
    /// 单次建连时间预算，默认 10 秒且不超过 `request_timeout`。
    connect_timeout: Duration,
    /// 单次请求体字节上限，默认 1 MiB，最大 16 MiB。
    max_request_body_bytes: usize,
    /// 单次响应体字节上限，默认 1 MiB，最大 16 MiB。
    max_response_body_bytes: usize,
    /// 单主机最大空闲连接保留数，默认 8，范围 `1..=64`。
    max_idle_connections_per_host: usize,
    /// 空闲连接最大存活时长，默认 60 秒，范围 `1s..=1h`。
    idle_connection_timeout: Duration,
    /// 受控重定向最大跳数；默认 `0`（禁用自动重定向），最大 `10`。
    max_redirects: usize,
    /// 显式信任的自定义根 CA 证书 PEM 列表；为空时使用默认 WebPKI/平台根证书。
    custom_root_cas: Vec<Vec<u8>>,
    /// 默认重试策略（`Copy` 值类型）。
    retry_policy: RetryPolicy,
    /// 默认单飞合并与完成缓存策略。
    deduplication_policy: DeduplicationPolicy,
}

impl Default for HttpConfig {
    /// 经由 [`HttpConfigBuilder::build`] 生成默认有界配置，保证与建造者校验路径完全一致。
    fn default() -> Self {
        Self::builder()
            .build()
            .expect("默认 HTTP 配置必定满足所有边界约束")
    }
}

impl HttpConfig {
    /// 创建配置建造者。
    #[must_use]
    pub fn builder() -> HttpConfigBuilder {
        HttpConfigBuilder::default()
    }

    /// 返回配置的基地址文本（若已配置）；URL 内容不会出现在 `Debug` 或错误中。
    #[must_use]
    pub fn base_url(&self) -> Option<&str> {
        self.base_url.as_ref().map(Url::as_str)
    }

    /// 内部借用已解析基地址，避免每次请求重新解析 URL。
    pub(crate) fn base_url_ref(&self) -> Option<&Url> {
        self.base_url.as_ref()
    }

    /// 返回默认请求头集合。
    #[must_use]
    pub fn default_headers(&self) -> &HttpHeaders {
        &self.default_headers
    }

    /// 返回单次请求总时间预算。
    #[must_use]
    pub const fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    /// 返回单次连接建立时间预算。
    #[must_use]
    pub const fn connect_timeout(&self) -> Duration {
        self.connect_timeout
    }

    /// 返回请求体最大字节上限。
    #[must_use]
    pub const fn max_request_body_bytes(&self) -> usize {
        self.max_request_body_bytes
    }

    /// 返回响应体最大字节上限。
    #[must_use]
    pub const fn max_response_body_bytes(&self) -> usize {
        self.max_response_body_bytes
    }

    /// 返回每个主机的最大空闲连接数。
    #[must_use]
    pub const fn max_idle_connections_per_host(&self) -> usize {
        self.max_idle_connections_per_host
    }

    /// 返回空闲连接保留时长。
    #[must_use]
    pub const fn idle_connection_timeout(&self) -> Duration {
        self.idle_connection_timeout
    }

    /// 返回受控重定向允许的最大跳数（`0` 表示禁用自动重定向）。
    #[must_use]
    pub const fn max_redirects(&self) -> usize {
        self.max_redirects
    }

    /// 返回已配置的自定义根 CA 证书数量（`0` 表示使用默认信任根）。
    #[must_use]
    pub fn custom_root_ca_count(&self) -> usize {
        self.custom_root_cas.len()
    }

    /// 内部借用自定义根 CA PEM 块切片，供同步与异步客户端构建 TLS 配置。
    pub(crate) fn custom_root_cas(&self) -> &[Vec<u8>] {
        &self.custom_root_cas
    }

    /// 返回默认重试策略。
    #[must_use]
    pub const fn retry_policy(&self) -> RetryPolicy {
        self.retry_policy
    }

    /// 返回默认单飞合并与完成缓存策略。
    #[must_use]
    pub const fn deduplication_policy(&self) -> DeduplicationPolicy {
        self.deduplication_policy
    }
}

impl fmt::Debug for HttpConfig {
    /// 仅展示脱敏后的配置布尔标记、数量与时间/字节预算。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpConfig")
            .field("base_url_configured", &self.base_url.is_some())
            .field("default_headers", &self.default_headers)
            .field("request_timeout", &self.request_timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field("max_request_body_bytes", &self.max_request_body_bytes)
            .field("max_response_body_bytes", &self.max_response_body_bytes)
            .field(
                "max_idle_connections_per_host",
                &self.max_idle_connections_per_host,
            )
            .field("idle_connection_timeout", &self.idle_connection_timeout)
            .field("max_redirects", &self.max_redirects)
            .field("custom_root_ca_count", &self.custom_root_cas.len())
            .field("retry_policy", &self.retry_policy)
            .field("deduplication_policy", &self.deduplication_policy)
            .finish()
    }
}

/// [`HttpConfig`] 的链式建造者。
#[derive(Clone, Default)]
pub struct HttpConfigBuilder {
    /// 可选基地址。
    base_url: Option<Url>,
    /// 默认请求头集合。
    default_headers: HttpHeaders,
    /// 可选请求总预算（默认 30 秒）。
    request_timeout: Option<Duration>,
    /// 可选建连预算（默认 `min(10s, request_timeout)`）。
    connect_timeout: Option<Duration>,
    /// 可选请求体上限（默认 1 MiB）。
    max_request_body_bytes: Option<usize>,
    /// 可选响应体上限（默认 1 MiB）。
    max_response_body_bytes: Option<usize>,
    /// 可选单主机空闲连接数（默认 8）。
    max_idle_connections_per_host: Option<usize>,
    /// 可选空闲连接保留时长（默认 60 秒）。
    idle_connection_timeout: Option<Duration>,
    /// 可选受控重定向跳数上限（默认 0）。
    max_redirects: Option<usize>,
    /// 已拆分的自定义根 CA 证书 PEM 列表。
    custom_root_cas: Vec<Vec<u8>>,
    /// 可选重试策略。
    retry_policy: Option<RetryPolicy>,
    /// 可选去重与缓存策略。
    deduplication_policy: Option<DeduplicationPolicy>,
}

impl fmt::Debug for HttpConfigBuilder {
    /// 脱敏展示各建造字段状态，不回显 URL、Header 值或证书原文。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpConfigBuilder")
            .field("base_url_configured", &self.base_url.is_some())
            .field("default_headers", &self.default_headers)
            .field("request_timeout", &self.request_timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field("max_request_body_bytes", &self.max_request_body_bytes)
            .field("max_response_body_bytes", &self.max_response_body_bytes)
            .field(
                "max_idle_connections_per_host",
                &self.max_idle_connections_per_host,
            )
            .field("idle_connection_timeout", &self.idle_connection_timeout)
            .field("max_redirects", &self.max_redirects)
            .field("custom_root_ca_count", &self.custom_root_cas.len())
            .field("retry_policy", &self.retry_policy)
            .field("deduplication_policy", &self.deduplication_policy)
            .finish()
    }
}

impl HttpConfigBuilder {
    /// 设置解析相对请求所使用的 HTTP/HTTPS 基地址。
    ///
    /// # Errors
    ///
    /// URL 含控制字符、userinfo、fragment、非 HTTP(S) scheme 或超 8 KiB 时返回 [`HttpError::InvalidUrl`]。
    pub fn base_url(mut self, value: impl AsRef<str>) -> Result<Self, HttpError> {
        request::validate_raw_url(value.as_ref())?;
        let url = Url::parse(value.as_ref()).map_err(|_| HttpError::InvalidUrl)?;
        request::validate_absolute_url(&url)?;
        self.base_url = Some(url);
        Ok(self)
    }

    /// 整体替换默认请求头集合。
    #[must_use]
    pub fn default_headers(mut self, headers: HttpHeaders) -> Self {
        self.default_headers = headers;
        self
    }

    /// 设置单条默认请求头（同名旧项会被替换）。
    ///
    /// # Errors
    ///
    /// 名称、值非法或超出 Header 预算返回对应 [`HttpError`]。
    pub fn with_default_header(
        mut self,
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<Self, HttpError> {
        self.default_headers.set(name, value)?;
        Ok(self)
    }

    /// 设置单次请求总时间预算（范围 `(0, 1h]`）。
    ///
    /// # Errors
    ///
    /// 零时长或超过 1 小时返回 `HttpError::InvalidConfig { field: "request_timeout" }`。
    pub fn request_timeout(mut self, timeout: Duration) -> Result<Self, HttpError> {
        validate_timeout(timeout, "request_timeout")?;
        self.request_timeout = Some(timeout);
        Ok(self)
    }

    /// 设置单次建连时间预算（范围 `(0, 1h]` 且构建期不得超过 `request_timeout`）。
    ///
    /// # Errors
    ///
    /// 零时长或超过 1 小时返回 `HttpError::InvalidConfig { field: "connect_timeout" }`。
    pub fn connect_timeout(mut self, timeout: Duration) -> Result<Self, HttpError> {
        validate_timeout(timeout, "connect_timeout")?;
        self.connect_timeout = Some(timeout);
        Ok(self)
    }

    /// 设置请求体最大字节上限（`1..=16 MiB`）。
    ///
    /// # Errors
    ///
    /// 超出范围返回 `HttpError::InvalidConfig { field: "max_request_body_bytes" }`。
    pub fn max_request_body_bytes(mut self, limit: usize) -> Result<Self, HttpError> {
        validate_byte_limit(limit, "max_request_body_bytes")?;
        self.max_request_body_bytes = Some(limit);
        Ok(self)
    }

    /// 设置响应体最大字节上限（`1..=16 MiB`）。
    ///
    /// # Errors
    ///
    /// 超出范围返回 `HttpError::InvalidConfig { field: "max_response_body_bytes" }`。
    pub fn max_response_body_bytes(mut self, limit: usize) -> Result<Self, HttpError> {
        validate_byte_limit(limit, "max_response_body_bytes")?;
        self.max_response_body_bytes = Some(limit);
        Ok(self)
    }

    /// 设置单主机允许保留的最大空闲连接数（`1..=64`）。
    ///
    /// # Errors
    ///
    /// 超出范围返回 `HttpError::InvalidConfig { field: "max_idle_connections_per_host" }`。
    pub fn max_idle_connections_per_host(mut self, max: usize) -> Result<Self, HttpError> {
        if !(1..=64).contains(&max) {
            return Err(HttpError::InvalidConfig {
                field: "max_idle_connections_per_host",
            });
        }
        self.max_idle_connections_per_host = Some(max);
        Ok(self)
    }

    /// 设置空闲连接最大保留时长（`1s..=1h`）。
    ///
    /// # Errors
    ///
    /// 超出范围返回 `HttpError::InvalidConfig { field: "idle_connection_timeout" }`。
    pub fn idle_connection_timeout(mut self, timeout: Duration) -> Result<Self, HttpError> {
        if !(Duration::from_secs(1)..=Duration::from_secs(60 * 60)).contains(&timeout) {
            return Err(HttpError::InvalidConfig {
                field: "idle_connection_timeout",
            });
        }
        self.idle_connection_timeout = Some(timeout);
        Ok(self)
    }

    /// 设置受控重定向允许的最大跳数（默认 `0` 禁用自动重定向，最大 `10`）。
    ///
    /// 启用后，跨源重定向或 HTTPS 降级为 HTTP 时会自动剥离 `Authorization`、
    /// `Proxy-Authorization`、`Cookie` 与 `Set-Cookie` 等敏感头。
    ///
    /// # Errors
    ///
    /// 超过 `10` 时返回 `HttpError::InvalidConfig { field: "max_redirects" }`。
    pub fn max_redirects(mut self, max_redirects: usize) -> Result<Self, HttpError> {
        if max_redirects > MAX_REDIRECTS_LIMIT {
            return Err(HttpError::InvalidConfig {
                field: "max_redirects",
            });
        }
        self.max_redirects = Some(max_redirects);
        Ok(self)
    }

    /// 追加自定义根 CA 证书（PEM 格式，可包含单张或多张 `CERTIFICATE` 块）。
    ///
    /// 配置后，同步与异步客户端将仅信任所提供的根 CA 证书，并仍严格执行证书链与主机名校验。
    ///
    /// # Errors
    ///
    /// 输入为空、超过 256 KiB、不含有效 `-----BEGIN CERTIFICATE-----` 块或累计证书数超过 32 时，
    /// 返回 `HttpError::InvalidConfig { field: "root_ca" }`。
    pub fn with_root_ca_pem(mut self, pem: impl AsRef<[u8]>) -> Result<Self, HttpError> {
        let bytes = pem.as_ref();
        if bytes.is_empty() || bytes.len() > MAX_ROOT_CA_PEM_BYTES {
            return Err(HttpError::InvalidConfig { field: "root_ca" });
        }
        let blocks = split_pem_certificates(bytes)?;
        if self.custom_root_cas.len().saturating_add(blocks.len()) > MAX_ROOT_CA_CERTS {
            return Err(HttpError::InvalidConfig { field: "root_ca" });
        }
        self.custom_root_cas.extend(blocks);
        Ok(self)
    }

    /// 设置默认重试策略。
    #[must_use]
    pub const fn retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = Some(policy);
        self
    }

    /// 设置默认单飞合并与完成缓存策略。
    #[must_use]
    pub const fn deduplication_policy(mut self, policy: DeduplicationPolicy) -> Self {
        self.deduplication_policy = Some(policy);
        self
    }

    /// 完成组合约束检查并生成不可变 [`HttpConfig`]。
    ///
    /// # Errors
    ///
    /// 当显式设置的 `connect_timeout` 大于 `request_timeout` 时返回
    /// `HttpError::InvalidConfig { field: "connect_timeout" }`。
    pub fn build(self) -> Result<HttpConfig, HttpError> {
        let request_timeout = self.request_timeout.unwrap_or(Duration::from_secs(30));
        let connect_timeout = self
            .connect_timeout
            .unwrap_or_else(|| Duration::from_secs(10).min(request_timeout));
        if connect_timeout > request_timeout {
            return Err(HttpError::InvalidConfig {
                field: "connect_timeout",
            });
        }
        Ok(HttpConfig {
            base_url: self.base_url,
            default_headers: self.default_headers,
            request_timeout,
            connect_timeout,
            max_request_body_bytes: self.max_request_body_bytes.unwrap_or(1024 * 1024),
            max_response_body_bytes: self.max_response_body_bytes.unwrap_or(1024 * 1024),
            max_idle_connections_per_host: self.max_idle_connections_per_host.unwrap_or(8),
            idle_connection_timeout: self
                .idle_connection_timeout
                .unwrap_or(Duration::from_secs(60)),
            max_redirects: self.max_redirects.unwrap_or(0),
            custom_root_cas: self.custom_root_cas,
            retry_policy: self.retry_policy.unwrap_or_default(),
            deduplication_policy: self.deduplication_policy.unwrap_or_default(),
        })
    }
}

/// 将单份或多证书拼接 PEM 拆分为独立的 `-----BEGIN CERTIFICATE-----` 块。
fn split_pem_certificates(pem: &[u8]) -> Result<Vec<Vec<u8>>, HttpError> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";

    let text =
        std::str::from_utf8(pem).map_err(|_| HttpError::InvalidConfig { field: "root_ca" })?;
    let mut certs = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(BEGIN) {
        let after_begin = &rest[start..];
        let Some(end_offset) = after_begin.find(END) else {
            return Err(HttpError::InvalidConfig { field: "root_ca" });
        };
        let end = end_offset + END.len();
        certs.push(after_begin.as_bytes()[..end].to_vec());
        rest = &after_begin[end..];
    }
    if certs.is_empty() {
        return Err(HttpError::InvalidConfig { field: "root_ca" });
    }
    Ok(certs)
}

/// 检查网络超时预算位于 `(0, 1h]`。
fn validate_timeout(value: Duration, field: &'static str) -> Result<(), HttpError> {
    if value.is_zero() || value > Duration::from_secs(60 * 60) {
        return Err(HttpError::InvalidConfig { field });
    }
    Ok(())
}

/// 检查请求或响应体预算位于 `1..=16 MiB`。
fn validate_byte_limit(value: usize, field: &'static str) -> Result<(), HttpError> {
    if !(1..=MAX_REQUEST_OR_RESPONSE_BYTES).contains(&value) {
        return Err(HttpError::InvalidConfig { field });
    }
    Ok(())
}
