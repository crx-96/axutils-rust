//! 显式即时校验的 HTTP 请求建造者（[`HttpRequestBuilder`]）。

use std::{fmt, time::Duration};

use bytes::Bytes;

use super::{HttpRequest, MAX_REQUEST_BODY_BYTES};
use crate::{
    deduplication::DeduplicationPolicy,
    error::HttpError,
    headers::{HttpHeaders, format_bearer_header},
    method::HttpMethod,
    retry::RetryPolicy,
};

/// [`HttpRequest`] 的独立建造者，每个校验步骤即时返回 `Result`。
#[derive(Default)]
pub struct HttpRequestBuilder {
    /// 必填请求方法。
    method: Option<HttpMethod>,
    /// 必填原始 URL 或相对路径文本。
    url: Option<String>,
    /// 请求头集合。
    headers: HttpHeaders,
    /// 可选零拷贝请求体。
    body: Option<Bytes>,
    /// 可选总时间预算。
    timeout: Option<Duration>,
    /// 可选重试策略。
    retry_policy: Option<RetryPolicy>,
    /// 可选去重策略。
    deduplication_policy: Option<DeduplicationPolicy>,
}

impl fmt::Debug for HttpRequestBuilder {
    /// 脱敏展示各建造字段状态。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpRequestBuilder")
            .field("method", &self.method)
            .field("url_configured", &self.url.is_some())
            .field("headers", &self.headers)
            .field("body_len", &self.body.as_ref().map(Bytes::len))
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl HttpRequestBuilder {
    /// 设置请求方法。
    #[must_use]
    pub fn method(mut self, method: HttpMethod) -> Self {
        self.method = Some(method);
        self
    }

    /// 设置绝对 URL 或相对路径。
    #[must_use]
    pub fn url(mut self, url: impl AsRef<str>) -> Self {
        self.url = Some(url.as_ref().to_owned());
        self
    }

    /// 设置请求头（替换同名旧项）。
    ///
    /// # Errors
    ///
    /// 名称、值非法或超预算返回对应 [`HttpError`]。
    pub fn header(
        mut self,
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<Self, HttpError> {
        self.headers.set(name, value)?;
        Ok(self)
    }

    /// 追加请求头。
    ///
    /// # Errors
    ///
    /// 名称、值非法、敏感头重复或超预算返回对应 [`HttpError`]。
    pub fn append_header(
        mut self,
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<Self, HttpError> {
        self.headers.append(name, value)?;
        Ok(self)
    }

    /// 设置 `Authorization: Bearer <token>` 认证头（替换已有同名头）。
    ///
    /// 拒绝空令牌或含空白/控制字符的令牌。
    ///
    /// # Errors
    ///
    /// 令牌非法或超出 Header 预算返回对应 [`HttpError`]。
    pub fn bearer_auth(mut self, token: impl AsRef<str>) -> Result<Self, HttpError> {
        let value = format_bearer_header(token.as_ref())?;
        self.headers.set("authorization", value.as_bytes())?;
        Ok(self)
    }

    /// 设置零拷贝请求体。
    ///
    /// # Errors
    ///
    /// 超过 16 MiB 返回 [`HttpError::RequestBodyTooLarge`]。
    pub fn body(mut self, body: impl Into<Bytes>) -> Result<Self, HttpError> {
        let body = body.into();
        if body.len() > MAX_REQUEST_BODY_BYTES {
            return Err(HttpError::RequestBodyTooLarge {
                limit: MAX_REQUEST_BODY_BYTES,
            });
        }
        self.body = Some(body);
        Ok(self)
    }

    /// 设置请求总时间预算。
    ///
    /// # Errors
    ///
    /// 零时长或超过 1 小时返回 `HttpError::InvalidRequest { field: "timeout" }`。
    pub fn timeout(mut self, timeout: Duration) -> Result<Self, HttpError> {
        if timeout.is_zero() || timeout > Duration::from_secs(60 * 60) {
            return Err(HttpError::InvalidRequest { field: "timeout" });
        }
        self.timeout = Some(timeout);
        Ok(self)
    }

    /// 设置请求级重试策略。
    #[must_use]
    pub const fn retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = Some(policy);
        self
    }

    /// 设置请求级去重策略。
    #[must_use]
    pub const fn deduplication_policy(mut self, policy: DeduplicationPolicy) -> Self {
        self.deduplication_policy = Some(policy);
        self
    }

    /// 校验必填字段并构建 [`HttpRequest`]。
    ///
    /// # Errors
    ///
    /// 缺失方法、缺失 URL 或 URL 非法时返回对应 [`HttpError`]。
    pub fn build(self) -> Result<HttpRequest, HttpError> {
        let mut request = HttpRequest::new(
            self.method
                .ok_or(HttpError::InvalidRequest { field: "method" })?,
            self.url.ok_or(HttpError::InvalidRequest { field: "url" })?,
        )?;
        request.headers = self.headers;
        request.body = self.body;
        request.timeout = self.timeout;
        request.retry_policy = self.retry_policy;
        request.deduplication_policy = self.deduplication_policy;
        Ok(request)
    }
}
