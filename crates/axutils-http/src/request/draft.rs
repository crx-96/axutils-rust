//! 同步与异步链式请求构造器共享的无 I/O 请求草稿（[`RequestDraft`]）。

use std::{fmt, time::Duration};

use bytes::Bytes;
#[cfg(feature = "json")]
use serde::Serialize;
#[cfg(feature = "json")]
use url::form_urlencoded;

#[cfg(feature = "json")]
use super::target::{RequestTarget, validate_absolute_url, validate_relative_target};
use super::{HttpRequest, MAX_REQUEST_BODY_BYTES};
use crate::{
    deduplication::DeduplicationPolicy,
    error::HttpError,
    headers::{HttpHeaders, format_bearer_header},
    method::HttpMethod,
    options::HttpRequestOptions,
    retry::RetryPolicy,
};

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

    /// 在尚未出错时设置 `Authorization: Bearer <token>` 认证头（替换已有同名头）。
    pub(crate) fn bearer_auth(&mut self, token: impl AsRef<str>) {
        if let Ok(req) = &mut self.result {
            match format_bearer_header(token.as_ref())
                .and_then(|value| req.headers.set("authorization", value.as_bytes()))
            {
                Ok(()) => {}
                Err(err) => self.result = Err(err),
            }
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
