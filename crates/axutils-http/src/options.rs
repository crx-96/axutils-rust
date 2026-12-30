//! 单次 HTTP 调用的可选覆盖配置（[`HttpRequestOptions`]）。

use std::{fmt, time::Duration};

use crate::{
    deduplication::DeduplicationPolicy,
    error::HttpError,
    headers::{HttpHeaders, format_bearer_header},
    retry::RetryPolicy,
};

/// 单次 HTTP 请求可复用的可选参数覆盖集。
///
/// 未设置的字段（`None`）在执行时沿用客户端 `HttpConfig` 的默认值。
#[derive(Clone, Default, Eq, PartialEq)]
pub struct HttpRequestOptions {
    /// 本次请求的附加/覆盖 Header 集合。
    headers: HttpHeaders,
    /// 可选请求总时间预算覆盖。
    timeout: Option<Duration>,
    /// 可选重试策略覆盖。
    retry_policy: Option<RetryPolicy>,
    /// 可选请求合并与完成缓存策略覆盖。
    deduplication_policy: Option<DeduplicationPolicy>,
}

impl HttpRequestOptions {
    /// 创建空的单次调用选项。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置单次调用 Header（替换同名旧项）。
    ///
    /// # Errors
    ///
    /// 名称、值非法或超出 Header 预算时返回对应 [`HttpError`]。
    pub fn with_header(
        mut self,
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<Self, HttpError> {
        self.headers.set(name, value)?;
        Ok(self)
    }

    /// 追加单次调用 Header（保留非敏感头重复顺序）。
    ///
    /// # Errors
    ///
    /// 名称、值非法、敏感头重复或超预算时返回对应 [`HttpError`]。
    pub fn append_header(
        mut self,
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<Self, HttpError> {
        self.headers.append(name, value)?;
        Ok(self)
    }

    /// 设置单次调用的 `Authorization: Bearer <token>` 认证头（替换已有同名头）。
    ///
    /// 拒绝空令牌或包含空白/控制字符的令牌，跨源请求时仍受客户端敏感头剥离规则保护。
    ///
    /// # Errors
    ///
    /// 令牌非法或超出 Header 预算时返回对应 [`HttpError`]。
    pub fn with_bearer_auth(mut self, token: impl AsRef<str>) -> Result<Self, HttpError> {
        let value = format_bearer_header(token.as_ref())?;
        self.headers.set("authorization", value.as_bytes())?;
        Ok(self)
    }

    /// 设置本次调用的总时间预算（范围 `(0, 1h]`）。
    ///
    /// # Errors
    ///
    /// 零时长或超过 1 小时返回 `HttpError::InvalidRequest { field: "timeout" }`。
    pub fn with_timeout(mut self, timeout: Duration) -> Result<Self, HttpError> {
        if timeout.is_zero() || timeout > Duration::from_secs(60 * 60) {
            return Err(HttpError::InvalidRequest { field: "timeout" });
        }
        self.timeout = Some(timeout);
        Ok(self)
    }

    /// 覆盖本次调用的完整重试策略。
    #[must_use]
    pub const fn with_retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = Some(policy);
        self
    }

    /// 仅覆盖本次调用的最大总尝试次数（含首次请求）。
    ///
    /// # Errors
    ///
    /// 超出 `1..=16` 时返回 `HttpError::InvalidConfig { field: "max_attempts" }`。
    pub fn with_max_attempts(mut self, max_attempts: u32) -> Result<Self, HttpError> {
        let policy = self
            .retry_policy
            .unwrap_or_default()
            .with_max_attempts(max_attempts)?;
        self.retry_policy = Some(policy);
        Ok(self)
    }

    /// 仅覆盖本次调用的最大额外重试次数（首次之外，`0` 表示不重试）。
    ///
    /// # Errors
    ///
    /// 超出 `0..=15` 时返回 `HttpError::InvalidConfig { field: "max_retries" }`。
    pub fn with_max_retries(mut self, max_retries: u32) -> Result<Self, HttpError> {
        let policy = self
            .retry_policy
            .unwrap_or_default()
            .with_max_retries(max_retries)?;
        self.retry_policy = Some(policy);
        Ok(self)
    }

    /// 覆盖本次调用的去重与完成缓存策略。
    #[must_use]
    pub const fn with_deduplication_policy(mut self, policy: DeduplicationPolicy) -> Self {
        self.deduplication_policy = Some(policy);
        self
    }

    /// 返回当前配置的 Header 集合引用。
    #[must_use]
    pub fn headers(&self) -> &HttpHeaders {
        &self.headers
    }

    /// 返回可选总时间预算。
    #[must_use]
    pub const fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// 返回可选重试策略。
    #[must_use]
    pub const fn retry_policy(&self) -> Option<RetryPolicy> {
        self.retry_policy
    }

    /// 返回可选去重策略。
    #[must_use]
    pub const fn deduplication_policy(&self) -> Option<DeduplicationPolicy> {
        self.deduplication_policy
    }

    /// 消费并拆解所有已校验选项，供链式请求构造器直接合并。
    #[cfg(any(feature = "sync", feature = "async"))]
    pub(crate) fn into_parts(
        self,
    ) -> (
        HttpHeaders,
        Option<Duration>,
        Option<RetryPolicy>,
        Option<DeduplicationPolicy>,
    ) {
        (
            self.headers,
            self.timeout,
            self.retry_policy,
            self.deduplication_policy,
        )
    }
}

impl fmt::Debug for HttpRequestOptions {
    /// 仅打印脱敏后的 Header 统计与策略参数。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpRequestOptions")
            .field("headers", &self.headers)
            .field("timeout", &self.timeout)
            .field("retry_policy", &self.retry_policy)
            .field("deduplication_policy", &self.deduplication_policy)
            .finish()
    }
}
