//! 同步 [`HttpClient`] 专用的链式请求构造器（[`SyncRequestBuilder`]）。

use std::time::Duration;

use bytes::Bytes;
#[cfg(feature = "json")]
use serde::{Serialize, de::DeserializeOwned};

use super::HttpClient;
use crate::{
    deduplication::DeduplicationPolicy,
    error::HttpError,
    headers::HttpHeaders,
    method::HttpMethod,
    options::HttpRequestOptions,
    request::{HttpRequest, RequestDraft},
    response::HttpResponse,
    retry::RetryPolicy,
    telemetry,
};

/// 同步 [`HttpClient`] 专用的链式请求构造器。
///
/// 所有配置方法均支持无缝链式调用，并在最终 [`Self::send`] 或 [`Self::build`] 时返回首个错误。
#[derive(Debug)]
pub struct SyncRequestBuilder<'a> {
    /// 借用的同步客户端实例。
    client: &'a HttpClient,
    /// 共享链式请求草稿。
    draft: RequestDraft,
}

impl<'a> SyncRequestBuilder<'a> {
    /// 以指定同步客户端、方法与原始 URL/相对路径初始化链式构造器。
    pub(super) fn new(client: &'a HttpClient, method: HttpMethod, url: &str) -> Self {
        Self {
            client,
            draft: RequestDraft::new(method, url),
        }
    }

    /// 设置单条请求头（替换同名旧项）。
    #[must_use]
    pub fn header(mut self, name: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> Self {
        self.draft.header(name, value);
        self
    }

    /// 追加单条请求头（非敏感头保留重复顺序）。
    #[must_use]
    pub fn append_header(mut self, name: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> Self {
        self.draft.append_header(name, value);
        self
    }

    /// 设置 `Authorization: Bearer <token>` 认证头（替换已有同名头）。
    ///
    /// 拒绝空令牌或含空白/控制字符的令牌。
    #[must_use]
    pub fn bearer_auth(mut self, token: impl AsRef<str>) -> Self {
        self.draft.bearer_auth(token);
        self
    }

    /// 批量追加请求头集合。
    #[must_use]
    pub fn headers(mut self, headers: HttpHeaders) -> Self {
        self.draft.headers(headers);
        self
    }

    /// 设置零拷贝原始请求体（支持 `Bytes`、`Vec<u8>`、`&'static [u8]`、`String` 等）。
    #[must_use]
    pub fn body(mut self, body: impl Into<Bytes>) -> Self {
        self.draft.body(body);
        self
    }

    /// 序列化并追加 URL 查询参数（需要启用 `json` feature）。
    #[cfg(feature = "json")]
    #[cfg_attr(docsrs, doc(cfg(feature = "json")))]
    #[must_use]
    pub fn query<Q: Serialize + ?Sized>(mut self, query: &Q) -> Self {
        self.draft.query(query);
        self
    }

    /// 序列化 JSON 请求体并在缺失时补充 `Content-Type: application/json`（需要启用 `json` feature）。
    #[cfg(feature = "json")]
    #[cfg_attr(docsrs, doc(cfg(feature = "json")))]
    #[must_use]
    pub fn json<B: Serialize + ?Sized>(mut self, body: &B) -> Self {
        self.draft.json(body);
        self
    }

    /// 序列化 URL 编码表单并在缺失时补充 `Content-Type: application/x-www-form-urlencoded`（需要启用 `json` feature）。
    #[cfg(feature = "json")]
    #[cfg_attr(docsrs, doc(cfg(feature = "json")))]
    #[must_use]
    pub fn form<F: Serialize + ?Sized>(mut self, form: &F) -> Self {
        self.draft.form(form);
        self
    }

    /// 覆盖本次请求总时间预算。
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.draft.timeout(timeout);
        self
    }

    /// 覆盖本次请求重试策略。
    #[must_use]
    pub fn retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.draft.retry_policy(policy);
        self
    }

    /// 覆盖本次请求合并与完成缓存策略。
    #[must_use]
    pub fn deduplication_policy(mut self, policy: DeduplicationPolicy) -> Self {
        self.draft.deduplication_policy(policy);
        self
    }

    /// 批量应用 [`HttpRequestOptions`]。
    #[must_use]
    pub fn options(mut self, options: HttpRequestOptions) -> Self {
        self.draft.options(options);
        self
    }

    /// 仅构造并返回 [`HttpRequest`]，不立即发送。
    ///
    /// # Errors
    ///
    /// 链式配置中出现任意校验或序列化失败时返回首个 [`HttpError`]。
    pub fn build(self) -> Result<HttpRequest, HttpError> {
        self.draft.build()
    }

    /// 构造并同步发送请求。
    ///
    /// # Errors
    ///
    /// 请求校验、序列化、网络传输或预算超限时返回脱敏 [`HttpError`]。
    pub fn send(self) -> Result<HttpResponse, HttpError> {
        match self.draft.build() {
            Ok(request) => self.client.execute(request),
            Err(error) => {
                let result = Err(error);
                telemetry::record_completion("sync", &result, None);
                result
            }
        }
    }

    /// 构造并同步发送请求，校验 2xx 状态码后反序列化 JSON 响应体（需要启用 `json` feature）。
    ///
    /// 非 2xx 状态码会优先返回 [`HttpError::HttpStatus`]，避免掩盖服务端错误为 JSON 解码失败。
    ///
    /// # Errors
    ///
    /// 请求校验、传输失败、非 2xx 状态码或 JSON 反序列化失败时返回脱敏 [`HttpError`]。
    #[cfg(feature = "json")]
    #[cfg_attr(docsrs, doc(cfg(feature = "json")))]
    pub fn send_json<T: DeserializeOwned>(self) -> Result<T, HttpError> {
        self.send()?.error_for_status()?.json()
    }
}
