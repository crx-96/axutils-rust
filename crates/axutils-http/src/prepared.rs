//! 请求准备、跨源判断、受控重定向决策（含跨域敏感头剥离）与缓存资格判定。

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use url::Url;

use crate::{
    config::HttpConfig,
    deduplication::DeduplicationPolicy,
    error::{HttpError, HttpTransportErrorKind},
    headers::HttpHeaders,
    method::HttpMethod,
    request::{self, HttpRequest, HttpRequestParts},
    response::HttpResponse,
    retry::RetryPolicy,
};

/// 已完成本地配置合并与预算校验、可供传输层执行的不可变请求上下文。
pub(crate) struct PreparedRequest {
    /// 解析并验证完成的最终 HTTP(S) 绝对 URL。
    pub(crate) url: Url,
    /// HTTP 方法。
    pub(crate) method: HttpMethod,
    /// 已完成跨源过滤与默认/请求合并的只读 Header 集合（通过 `Arc` 与合并键零拷贝共享）。
    pub(crate) headers: Arc<HttpHeaders>,
    /// 可选零拷贝共享请求体；重试与合并键共享同一底层内存块。
    pub(crate) body: Option<Bytes>,
    /// 最终生效的单次调用总时间预算。
    pub(crate) timeout: Duration,
    /// 最终生效的 `Copy` 重试策略。
    pub(crate) retry_policy: RetryPolicy,
    /// 最终生效的去重与完成缓存策略。
    pub(crate) deduplication_policy: DeduplicationPolicy,
    /// 请求是否显式指定了去重策略（用于允许带正文或非安全方法显式选择合并）。
    pub(crate) deduplication_opt_in: bool,
}

impl PreparedRequest {
    /// 合并客户端配置与单次请求选项，执行跨源默认敏感头剥离与请求体预算检查。
    pub(crate) fn prepare(config: &HttpConfig, request: HttpRequest) -> Result<Self, HttpError> {
        let HttpRequestParts {
            target,
            method,
            headers: request_headers,
            body,
            timeout,
            retry_policy,
            deduplication_policy,
        } = request.into_parts();

        let url = request::resolve_target(target, config.base_url_ref())?;
        let strip_sensitive_defaults = config
            .base_url_ref()
            .is_some_and(|base_url| !same_origin(base_url, &url));
        let headers = Arc::new(HttpHeaders::merge_request(
            config.default_headers(),
            request_headers,
            strip_sensitive_defaults,
        )?);
        let timeout = timeout.unwrap_or(config.request_timeout());
        let retry_policy = retry_policy.unwrap_or_else(|| config.retry_policy());
        let deduplication_opt_in = deduplication_policy.is_some();
        let deduplication_policy =
            deduplication_policy.unwrap_or_else(|| config.deduplication_policy());

        if let Some(body) = &body
            && body.len() > config.max_request_body_bytes()
        {
            return Err(HttpError::RequestBodyTooLarge {
                limit: config.max_request_body_bytes(),
            });
        }

        Ok(Self {
            url,
            method,
            headers,
            body,
            timeout,
            retry_policy,
            deduplication_policy,
            deduplication_opt_in,
        })
    }

    /// 构造单次执行尝试所用的可变跳步状态（用于支持可选受控重定向）。
    pub(crate) fn initial_hop(&self) -> HopRequest {
        HopRequest {
            url: self.url.clone(),
            method: self.method.clone(),
            headers: Arc::clone(&self.headers),
            body: self.body.clone(),
        }
    }
}

/// 单次网络尝试或重定向跳步实际发送的请求视图。
pub(crate) struct HopRequest {
    /// 当前跳步的目标绝对 URL。
    pub(crate) url: Url,
    /// 当前跳步的 HTTP 方法。
    pub(crate) method: HttpMethod,
    /// 当前跳步的只读 Header 集合（未跨源改写前零拷贝复用原始 `Arc`）。
    pub(crate) headers: Arc<HttpHeaders>,
    /// 当前跳步的零拷贝请求体。
    pub(crate) body: Option<Bytes>,
}

/// 单次底层网络尝试的失败分类：区分可按策略重试的传输失败与不可重试的本地错误。
pub(crate) enum AttemptError {
    /// 网络/超时/TLS/协议等传输层错误。
    Transport(HttpTransportErrorKind),
    /// 本地校验、响应体超限或重定向越界等确定性错误。
    Local(HttpError),
}

/// 构造统一脱敏的 [`HttpError::Transport`] 实例。
pub(crate) const fn transport_error(
    kind: HttpTransportErrorKind,
    attempts: u32,
    exhausted: bool,
) -> HttpError {
    HttpError::Transport {
        kind,
        attempts,
        exhausted,
    }
}

/// 判断两个绝对 URL 是否同源（协议、规范化主机与有效端口完全一致）。
pub(crate) fn same_origin(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left.host_str() == right.host_str()
        && left.port_or_known_default() == right.port_or_known_default()
}

/// 根据状态码与 `Location` 头计算下一跳受控重定向请求。
///
/// 返回 `Ok(None)` 表示当前状态码非重定向或无 `Location` 头，应直接返回响应；
/// 返回 `Ok(Some(next_hop))` 时保证：
/// - 校验新目标为合法 HTTP/HTTPS URL 且拒绝 userinfo 与超长地址；
/// - 跨源（scheme / host / port 任一变化）或 HTTPS -> HTTP 降级时自动剥离全部敏感头
///   （`Authorization`、`Proxy-Authorization`、`Cookie`、`Set-Cookie`）；
/// - 按 RFC 9110 处理 301/302/303 方法转换与正文清理，307/308 保留原方法与正文。
pub(crate) fn resolve_redirect_hop(
    current: &HopRequest,
    status: u16,
    location: Option<&[u8]>,
    redirects_followed: usize,
    max_redirects: usize,
) -> Result<Option<HopRequest>, HttpError> {
    if max_redirects == 0 || !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Ok(None);
    }
    let Some(raw_location) = location else {
        return Ok(None);
    };
    if redirects_followed >= max_redirects {
        return Err(HttpError::TooManyRedirects {
            limit: max_redirects,
        });
    }
    let location_str = std::str::from_utf8(raw_location).map_err(|_| HttpError::InvalidUrl)?;
    request::validate_raw_url(location_str)?;
    let next_url = current
        .url
        .join(location_str)
        .map_err(|_| HttpError::InvalidUrl)?;
    request::validate_absolute_url(&next_url)?;

    let cross_origin = !same_origin(&current.url, &next_url);
    let scheme_downgrade = current.url.scheme() == "https" && next_url.scheme() != "https";

    // 按 RFC 9110 规范调整方法与请求体。
    let (next_method, drop_body) = match status {
        303 => {
            if matches!(current.method, HttpMethod::Get | HttpMethod::Head) {
                (current.method.clone(), true)
            } else {
                (HttpMethod::Get, true)
            }
        }
        301 | 302 if matches!(current.method, HttpMethod::Post) => (HttpMethod::Get, true),
        _ => (current.method.clone(), false),
    };

    let next_body = if drop_body {
        None
    } else {
        current.body.clone()
    };

    let next_headers = if cross_origin || scheme_downgrade || drop_body {
        let mut cloned = (*current.headers).clone();
        if cross_origin || scheme_downgrade {
            cloned.strip_sensitive_headers();
        }
        if drop_body {
            cloned.strip_body_headers();
        }
        Arc::new(cloned)
    } else {
        Arc::clone(&current.headers)
    };

    Ok(Some(HopRequest {
        url: next_url,
        method: next_method,
        headers: next_headers,
        body: next_body,
    }))
}

/// 判断响应是否满足进入有界完成缓存的安全与 HTTP 语义条件。
pub(crate) fn cache_eligible(prepared: &PreparedRequest, response: &HttpResponse) -> bool {
    // 仅缓存无正文 GET/HEAD 的 2xx 成功响应。
    if !matches!(prepared.method, HttpMethod::Get | HttpMethod::Head)
        || prepared.body.is_some()
        || !response.is_success()
    {
        return false;
    }
    for (name, value) in prepared.headers.iter() {
        if name == "authorization"
            || name == "proxy-authorization"
            || name == "cookie"
            || name == "range"
            || name.starts_with("if-")
            || name == "pragma"
            || (name == "cache-control"
                && (contains_header_token(value, b"no-store")
                    || contains_header_token(value, b"no-cache")))
        {
            return false;
        }
    }
    for (name, value) in response.headers().iter() {
        if name == "set-cookie"
            || (name == "vary" && contains_header_token(value, b"*"))
            || (name == "cache-control"
                && (contains_header_token(value, b"no-store")
                    || contains_header_token(value, b"no-cache")))
        {
            return false;
        }
    }
    true
}

/// 在逗号分隔的 Header 指令中零分配匹配忽略大小写的指令 token。
fn contains_header_token(value: &[u8], expected: &[u8]) -> bool {
    value.split(|byte| *byte == b',').any(|part| {
        let directive = part.split(|byte| *byte == b'=').next().unwrap_or(part);
        directive.trim_ascii().eq_ignore_ascii_case(expected)
    })
}
