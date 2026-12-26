//! HTTP 请求模型（[`HttpRequest`]）、显式建造者（[`HttpRequestBuilder`]）与共享链式草稿（[`RequestDraft`]）。
//!
//! 请求体统一采用 [`bytes::Bytes`] 持有，使重试、单飞键构造与多端执行均保持 O(1) 零拷贝。

use std::{fmt, time::Duration};

use bytes::Bytes;
#[cfg(feature = "json")]
use serde::Serialize;
use url::Url;
#[cfg(feature = "json")]
use url::form_urlencoded;

use crate::{
    deduplication::DeduplicationPolicy, error::HttpError, headers::HttpHeaders, method::HttpMethod,
    options::HttpRequestOptions, retry::RetryPolicy,
};

/// 原始 URL 文本与规范化后绝对 URL 各自允许的最大字节长度（8 KiB）。
const MAX_URL_BYTES: usize = 8 * 1024;
/// 请求模型允许暂存的请求体绝对字节上限（16 MiB）；客户端配置可施加更小上限。
const MAX_REQUEST_BODY_BYTES: usize = 16 * 1024 * 1024;

/// 已解析或待结合基地址解析的请求目标地址。
#[derive(Clone)]
pub(crate) enum RequestTarget {
    /// 已校验的绝对 HTTP/HTTPS URL。
    Absolute(Url),
    /// 已通过原始长度与跨主机检查、待结合客户端基地址解析的相对路径。
    Relative(String),
}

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
        Ok(Self::from_target(method, parse_target(url.as_ref())?))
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

/// 同步 `SyncRequestBuilder` 与异步 `AsyncRequestBuilder` 共用的无 I/O 链式请求草稿。
///
/// 链式配置期间捕获首个发生的校验或序列化错误，并在调用 `.build()` 或 `.send()` 时统一返回。
pub(crate) struct RequestDraft {
    /// 当前暂存的合法请求，或链式阶段首次遇到的错误。
    result: Result<HttpRequest, HttpError>,
}

impl fmt::Debug for RequestDraft {
    /// 脱敏输出内部状态，不回显 URL、Header 或正文内容。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RequestDraft")
            .field("ok", &self.result.is_ok())
            .finish()
    }
}

impl RequestDraft {
    /// 以方法与原始 URL/相对路径初始化链式请求草稿。
    pub(crate) fn new(method: HttpMethod, url: &str) -> Self {
        Self {
            result: HttpRequest::new(method, url),
        }
    }

    /// 在尚未出错时设置单条请求头（替换同名旧项）。
    pub(crate) fn header(&mut self, name: impl AsRef<[u8]>, value: impl AsRef<[u8]>) {
        if let Ok(req) = &mut self.result
            && let Err(err) = req.headers.set(name, value)
        {
            self.result = Err(err);
        }
    }

    /// 在尚未出错时追加单条请求头。
    pub(crate) fn append_header(&mut self, name: impl AsRef<[u8]>, value: impl AsRef<[u8]>) {
        if let Ok(req) = &mut self.result
            && let Err(err) = req.headers.append(name, value)
        {
            self.result = Err(err);
        }
    }

    /// 批量设置 Header 集合中的每一项（按插入顺序应用）。
    pub(crate) fn headers(&mut self, headers: HttpHeaders) {
        if let Ok(req) = &mut self.result {
            for (name, value) in headers.iter() {
                if let Err(err) = req.headers.append(name, value) {
                    self.result = Err(err);
                    return;
                }
            }
        }
    }

    /// 设置零拷贝请求体。
    pub(crate) fn body(&mut self, body: impl Into<Bytes>) {
        if let Ok(req) = &mut self.result {
            let body = body.into();
            if body.len() > MAX_REQUEST_BODY_BYTES {
                self.result = Err(HttpError::RequestBodyTooLarge {
                    limit: MAX_REQUEST_BODY_BYTES,
                });
            } else {
                req.body = Some(body);
            }
        }
    }

    /// 序列化并追加 URL 查询参数（需要启用 `json` feature）。
    #[cfg(feature = "json")]
    pub(crate) fn query<Q: Serialize + ?Sized>(&mut self, query: &Q) {
        let Ok(req) = &mut self.result else {
            return;
        };
        let Ok(encoded) = serde_urlencoded::to_string(query) else {
            self.result = Err(HttpError::QuerySerialize);
            return;
        };
        if encoded.is_empty() {
            return;
        }
        match &mut req.target {
            RequestTarget::Absolute(parsed) => {
                {
                    let mut pairs = parsed.query_pairs_mut();
                    for (key, value) in form_urlencoded::parse(encoded.as_bytes()) {
                        pairs.append_pair(&key, &value);
                    }
                }
                if let Err(err) = validate_absolute_url(parsed) {
                    self.result = Err(err);
                }
            }
            RequestTarget::Relative(raw) => {
                if raw.contains('#') {
                    self.result = Err(HttpError::InvalidUrl);
                    return;
                }
                let separator = if raw.contains('?') {
                    if raw.ends_with('?') || raw.ends_with('&') {
                        ""
                    } else {
                        "&"
                    }
                } else {
                    "?"
                };
                let joined = format!("{raw}{separator}{encoded}");
                match validate_relative_target(joined) {
                    Ok(target) => req.target = target,
                    Err(err) => self.result = Err(err),
                }
            }
        }
    }

    /// 将 `body` 序列化为 JSON 请求体，并在未显式指定 `content-type` 时自动补充 `application/json`。
    #[cfg(feature = "json")]
    pub(crate) fn json<B: Serialize + ?Sized>(&mut self, body: &B) {
        let Ok(req) = &mut self.result else {
            return;
        };
        let Ok(serialized) = serde_json::to_vec(body) else {
            self.result = Err(HttpError::JsonSerialize);
            return;
        };
        if serialized.len() > MAX_REQUEST_BODY_BYTES {
            self.result = Err(HttpError::RequestBodyTooLarge {
                limit: MAX_REQUEST_BODY_BYTES,
            });
            return;
        }
        if !req.headers.contains("content-type")
            && let Err(err) = req.headers.append("content-type", "application/json")
        {
            self.result = Err(err);
            return;
        }
        req.body = Some(Bytes::from(serialized));
    }

    /// 将 `form` 序列化为 URL 编码表单体，并在未显式指定 `content-type` 时自动补充
    /// `application/x-www-form-urlencoded`。
    #[cfg(feature = "json")]
    pub(crate) fn form<F: Serialize + ?Sized>(&mut self, form: &F) {
        let Ok(req) = &mut self.result else {
            return;
        };
        let Ok(encoded) = serde_urlencoded::to_string(form) else {
            self.result = Err(HttpError::FormSerialize);
            return;
        };
        let bytes = encoded.into_bytes();
        if bytes.len() > MAX_REQUEST_BODY_BYTES {
            self.result = Err(HttpError::RequestBodyTooLarge {
                limit: MAX_REQUEST_BODY_BYTES,
            });
            return;
        }
        if !req.headers.contains("content-type")
            && let Err(err) = req
                .headers
                .append("content-type", "application/x-www-form-urlencoded")
        {
            self.result = Err(err);
            return;
        }
        req.body = Some(Bytes::from(bytes));
    }

    /// 设置总时间预算。
    pub(crate) fn timeout(&mut self, timeout: Duration) {
        if let Ok(req) = &mut self.result {
            if timeout.is_zero() || timeout > Duration::from_secs(60 * 60) {
                self.result = Err(HttpError::InvalidRequest { field: "timeout" });
            } else {
                req.timeout = Some(timeout);
            }
        }
    }

    /// 设置请求级重试策略。
    pub(crate) fn retry_policy(&mut self, policy: RetryPolicy) {
        if let Ok(req) = &mut self.result {
            req.retry_policy = Some(policy);
        }
    }

    /// 设置请求级去重与完成缓存策略。
    pub(crate) fn deduplication_policy(&mut self, policy: DeduplicationPolicy) {
        if let Ok(req) = &mut self.result {
            req.deduplication_policy = Some(policy);
        }
    }

    /// 批量应用已验证的 [`HttpRequestOptions`]。
    pub(crate) fn options(&mut self, options: HttpRequestOptions) {
        let (headers, timeout, retry_policy, deduplication_policy) = options.into_parts();
        self.headers(headers);
        if let Some(timeout) = timeout {
            self.timeout(timeout);
        }
        if let Some(retry_policy) = retry_policy {
            self.retry_policy(retry_policy);
        }
        if let Some(deduplication_policy) = deduplication_policy {
            self.deduplication_policy(deduplication_policy);
        }
    }

    /// 消费草稿并输出最终 [`HttpRequest`] 或首个链式错误。
    pub(crate) fn build(self) -> Result<HttpRequest, HttpError> {
        self.result
    }
}

/// 消费目标地址并结合可选基地址解析为最终已验证绝对 URL。
pub(crate) fn resolve_target(
    target: RequestTarget,
    base_url: Option<&Url>,
) -> Result<Url, HttpError> {
    match target {
        RequestTarget::Absolute(url) => Ok(url),
        RequestTarget::Relative(value) => {
            let resolved = base_url
                .ok_or(HttpError::InvalidUrl)?
                .join(&value)
                .map_err(|_| HttpError::InvalidUrl)?;
            validate_absolute_url(&resolved)?;
            Ok(resolved)
        }
    }
}

/// 校验原始地址并区分绝对/相对目标，拒绝伪装跨主机相对写法。
pub(crate) fn parse_target(value: &str) -> Result<RequestTarget, HttpError> {
    validate_raw_url(value)?;
    match Url::parse(value) {
        Ok(url) => {
            validate_absolute_url(&url)?;
            Ok(RequestTarget::Absolute(url))
        }
        Err(_) => validate_relative_target(value.to_owned()),
    }
}

/// 校验相对目标长度与跨主机特征，构造成 [`RequestTarget::Relative`]。
pub(crate) fn validate_relative_target(value: String) -> Result<RequestTarget, HttpError> {
    if value.len() > MAX_URL_BYTES
        || value.trim_matches(' ').starts_with("//")
        || value.contains('\\')
        || value.contains("://")
    {
        return Err(HttpError::InvalidUrl);
    }
    Ok(RequestTarget::Relative(value))
}

/// 在 URL 解析器规范化或剔除控制字符前，统一检查原始输入长度、控制字符与隐式空 userinfo。
pub(crate) fn validate_raw_url(value: &str) -> Result<(), HttpError> {
    if value.is_empty()
        || value.len() > MAX_URL_BYTES
        || value.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(HttpError::InvalidUrl);
    }
    if let Some((scheme, rest)) = value.trim_matches(' ').split_once(':')
        && (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
    {
        let authority = rest
            .trim_start_matches(['/', '\\'])
            .split(['/', '\\', '?', '#'])
            .next()
            .unwrap_or_default();
        if authority.contains('@') {
            return Err(HttpError::InvalidUrl);
        }
    }
    Ok(())
}

/// 校验规范化后的最终 HTTP(S) 绝对地址，拒绝 userinfo、fragment 与超 8 KiB URL。
pub(crate) fn validate_absolute_url(url: &Url) -> Result<(), HttpError> {
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || url.password().is_some()
        || !url.username().is_empty()
        || url.fragment().is_some()
        || url.as_str().len() > MAX_URL_BYTES
    {
        return Err(HttpError::InvalidUrl);
    }
    Ok(())
}
