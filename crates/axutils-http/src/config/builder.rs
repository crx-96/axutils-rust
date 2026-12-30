//! HTTP 客户端配置建造者（[`HttpConfigBuilder`]）及边界校验辅助函数。

use std::{fmt, str, time::Duration};

use url::Url;

use super::HttpConfig;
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

    let text = str::from_utf8(pem).map_err(|_| HttpError::InvalidConfig { field: "root_ca" })?;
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
