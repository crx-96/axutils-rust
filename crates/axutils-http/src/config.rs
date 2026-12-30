//! HTTP 客户端不可变配置（[`HttpConfig`]）与建造者（[`HttpConfigBuilder`]）。

mod builder;

use std::{fmt, time::Duration};

use url::Url;

use crate::{deduplication::DeduplicationPolicy, headers::HttpHeaders, retry::RetryPolicy};

pub use builder::HttpConfigBuilder;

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
