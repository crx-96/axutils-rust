//! HTTP 请求模型（[`HttpRequest`]）、显式建造者（[`HttpRequestBuilder`]）与共享链式草稿（[`RequestDraft`]）。
//!
//! 请求体统一采用 [`bytes::Bytes`] 持有，使重试、单飞键构造与多端执行均保持 O(1) 零拷贝。

mod builder;
mod draft;
mod target;

use std::{fmt, time::Duration};

use bytes::Bytes;

use crate::{
    deduplication::DeduplicationPolicy, error::HttpError, headers::HttpHeaders, method::HttpMethod,
    retry::RetryPolicy,
};

pub use builder::HttpRequestBuilder;
pub(crate) use draft::RequestDraft;
pub(crate) use target::{RequestTarget, resolve_target, validate_absolute_url, validate_raw_url};

/// 请求模型允许暂存的请求体绝对字节上限（16 MiB）；客户端配置可施加更小上限。
pub(super) const MAX_REQUEST_BODY_BYTES: usize = 16 * 1024 * 1024;

/// 消费 [`HttpRequest`] 后解构出的全部拥有型字段，供准备阶段零拷贝移交。
pub(crate) struct HttpRequestParts {
    /// 请求目标地址。
    pub(crate) target: RequestTarget,
    /// HTTP 请求方法。
    pub(crate) method: HttpMethod,
    /// 本次请求独有的已校验请求头集合。
    pub(crate) headers: HttpHeaders,
    /// 可选零拷贝共享请求体。
    pub(crate) body: Option<Bytes>,
    /// 可选请求级总时间预算覆盖。
    pub(crate) timeout: Option<Duration>,
    /// 可选请求级重试策略覆盖。
    pub(crate) retry_policy: Option<RetryPolicy>,
    /// 可选请求级去重与完成缓存策略覆盖。
    pub(crate) deduplication_policy: Option<DeduplicationPolicy>,
}

/// 已完成本地静态校验的 HTTP 请求对象。
///
/// 请求体使用 [`Bytes`] 存储，克隆请求不会深拷贝正文。`Debug` 始终脱敏 URL、Header 值与正文内容。
#[derive(Clone)]
pub struct HttpRequest {
    /// 目标地址（绝对或相对）。
    target: RequestTarget,
    /// 已校验的 HTTP 方法。
    method: HttpMethod,
    /// 请求级 Header 集合。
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

impl HttpRequest {
    /// 使用指定方法与 URL/相对路径创建请求。
    ///
    /// # Errors
    ///
    /// URL 非法、含控制字符、含 userinfo/fragment、超 8 KiB 或伪装跨主机相对路径时返回
    /// [`HttpError::InvalidUrl`]。
    pub fn new(method: HttpMethod, url: impl AsRef<str>) -> Result<Self, HttpError> {
        Ok(Self::from_target(
            method,
            target::parse_target(url.as_ref())?,
        ))
    }

    /// 由已校验目标地址直接构造请求，避免重复解析 URL。
    pub(crate) fn from_target(method: HttpMethod, target: RequestTarget) -> Self {
        Self {
            target,
            method,
            headers: HttpHeaders::new(),
            body: None,
            timeout: None,
            retry_policy: None,
            deduplication_policy: None,
        }
    }

    /// 创建显式请求建造者。
    #[must_use]
    pub fn builder() -> HttpRequestBuilder {
        HttpRequestBuilder::default()
    }

    /// 设置一条请求头（替换同名旧项）。
    ///
    /// # Errors
    ///
    /// 名称、值非法或超预算时返回对应 [`HttpError`]。
    pub fn with_header(
        mut self,
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<Self, HttpError> {
        self.headers.set(name, value)?;
        Ok(self)
    }

    /// 追加一条请求头（非敏感头保留重复顺序）。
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

    /// 设置零拷贝请求体（接受 `Bytes`、`Vec<u8>`、`&'static [u8]`、`String` 等）。
    ///
    /// # Errors
    ///
    /// 字节长度超过 16 MiB 绝对上限时返回 [`HttpError::RequestBodyTooLarge`]。
    pub fn with_body(mut self, body: impl Into<Bytes>) -> Result<Self, HttpError> {
        let body = body.into();
        if body.len() > MAX_REQUEST_BODY_BYTES {
            return Err(HttpError::RequestBodyTooLarge {
                limit: MAX_REQUEST_BODY_BYTES,
            });
        }
        self.body = Some(body);
        Ok(self)
    }

    /// 设置本次请求总时间预算（范围 `(0, 1h]`）。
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

    /// 覆盖本次请求使用的重试策略。
    #[must_use]
    pub const fn with_retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = Some(policy);
        self
    }

    /// 覆盖本次请求使用的去重与完成缓存策略。
    #[must_use]
    pub const fn with_deduplication_policy(mut self, policy: DeduplicationPolicy) -> Self {
        self.deduplication_policy = Some(policy);
        self
    }

    /// 返回请求方法引用。
    #[must_use]
    pub fn method(&self) -> &HttpMethod {
        &self.method
    }

    /// 返回已解析的 URL 字符串或相对路径。
    #[must_use]
    pub fn url(&self) -> &str {
        match &self.target {
            RequestTarget::Absolute(url) => url.as_str(),
            RequestTarget::Relative(value) => value,
        }
    }

    /// 返回请求头集合引用。
    #[must_use]
    pub fn headers(&self) -> &HttpHeaders {
        &self.headers
    }

    /// 返回请求体字节切片（若已设置）。
    #[must_use]
    pub fn body(&self) -> Option<&[u8]> {
        self.body.as_deref()
    }

    /// O(1) 零拷贝克隆请求体 [`Bytes`]（若已设置）。
    #[must_use]
    pub fn body_bytes(&self) -> Option<Bytes> {
        self.body.clone()
    }

    /// 返回请求级总时间预算覆盖值。
    #[must_use]
    pub const fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// 返回请求级重试策略覆盖值。
    #[must_use]
    pub const fn retry_policy(&self) -> Option<RetryPolicy> {
        self.retry_policy
    }

    /// 返回请求级去重策略覆盖值。
    #[must_use]
    pub const fn deduplication_policy(&self) -> Option<DeduplicationPolicy> {
        self.deduplication_policy
    }

    /// 消费请求并解构全部字段供准备阶段零拷贝移交。
    pub(crate) fn into_parts(self) -> HttpRequestParts {
        HttpRequestParts {
            target: self.target,
            method: self.method,
            headers: self.headers,
            body: self.body,
            timeout: self.timeout,
            retry_policy: self.retry_policy,
            deduplication_policy: self.deduplication_policy,
        }
    }
}

impl fmt::Debug for HttpRequest {
    /// 仅展示方法、预算与长度，绝不回显 URL、Header 值或请求体原文。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &"<redacted>")
            .field("headers", &self.headers)
            .field("body_len", &self.body.as_ref().map(Bytes::len))
            .field("timeout", &self.timeout)
            .field("retry_policy", &self.retry_policy)
            .field("deduplication_policy", &self.deduplication_policy)
            .finish()
    }
}
