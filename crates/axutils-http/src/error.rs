//! HTTP 领域脱敏错误定义与 [`ErrorMeta`] 元数据实现。
//!
//! [`HttpError`] 绝不保存 URL、请求/响应头、请求/响应体或底层传输库原始错误文本；
//! [`Error::source`] 恒返回 `None`，可安全用于日志、指标与 single-flight 多等待者共享传播。

use std::{error::Error, fmt};

use axutils_core::error::{ErrorCategory, ErrorMeta};

/// 可稳定归类的传输层错误细类。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub enum HttpTransportErrorKind {
    /// DNS 解析、TCP 建连、连接复位或异步 TLS 握手失败。
    Connection,
    /// 连接建立、响应读取或总请求预算超时。
    Timeout,
    /// 同步后端明确识别出的 TLS 握手、证书链或主机名校验失败。
    Tls,
    /// HTTP 协议解析、非法响应帧或重定向目标协议错误。
    Protocol,
    /// 其他未细分的本地或底层传输错误。
    Other,
}

/// HTTP 客户端统一脱敏错误枚举。
///
/// 枚举标注 `#[non_exhaustive]`；全局单例状态错误已独立收口至 `axutils_core::cell::GlobalError`，
/// 不再混入本业务错误枚举。
///
/// # Examples
///
/// ```
/// use axutils_core::error::{ErrorCategory, ErrorMeta};
/// use axutils_http::{HttpError, HttpTransportErrorKind};
///
/// let err = HttpError::Transport {
///     kind: HttpTransportErrorKind::Timeout,
///     attempts: 2,
///     exhausted: false,
/// };
/// assert_eq!(err.category(), ErrorCategory::Timeout);
/// assert_eq!(err.error_code(), "http_transport_timeout");
/// assert!(err.is_timeout());
/// assert!(err.is_retryable());
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum HttpError {
    /// 客户端或策略配置字段无效。
    InvalidConfig {
        /// 无效配置的固定字段分类，不包含 URL、证书或具体配置值。
        field: &'static str,
    },
    /// 单次请求字段或约束无效。
    InvalidRequest {
        /// 无效请求的固定字段分类，不包含 URL、Header 或正文原文。
        field: &'static str,
    },
    /// URL 不是合法的 HTTP/HTTPS 绝对地址或安全相对路径。
    InvalidUrl,
    /// Header 名称不是合法的 HTTP token 或超出长度限制。
    InvalidHeaderName,
    /// Header 值包含非法控制字符或超出单值长度限制。
    InvalidHeaderValue,
    /// Header 数量或总字节数超出预算上限。
    HeaderLimitExceeded,
    /// 敏感请求头（`Authorization`/`Cookie`/`Set-Cookie`）不允许重复设置或合并。
    DuplicateSensitiveHeader,
    /// 请求体字节数超出配置或模型上限。
    RequestBodyTooLarge {
        /// 允许的最大请求体字节数。
        limit: usize,
    },
    /// 响应体字节数超出配置上限。
    ResponseTooLarge {
        /// 允许的最大响应体字节数。
        limit: usize,
    },
    /// 响应体不是合法的 UTF-8 文本。
    InvalidUtf8,
    /// 使用 Serde JSON 序列化请求体失败。
    JsonSerialize,
    /// 使用 Serde URL 编码查询参数失败。
    QuerySerialize,
    /// 使用 Serde URL 编码表单请求体失败。
    FormSerialize,
    /// 使用 Serde JSON 反序列化响应体失败。
    JsonDeserialize,
    /// 受控重定向次数超过配置上限。
    TooManyRedirects {
        /// 允许的最大重定向跳数上限。
        limit: usize,
    },
    /// 底层网络传输失败。
    Transport {
        /// 传输层错误细类。
        kind: HttpTransportErrorKind,
        /// 已发起或完成的网络尝试次数。
        attempts: u32,
        /// 是否已用尽 `RetryPolicy::max_attempts()` 允许的总尝试次数。
        exhausted: bool,
    },
    /// 异步 HTTP 客户端必须在活跃的 Tokio 运行时上下文中调用。
    RuntimeRequired,
    /// 同步阻塞 HTTP 客户端禁止在 Tokio 异步运行时线程中直接调用。
    BlockingInAsyncRuntime,
    /// single-flight Leader 在发布结果前被取消且未能完成恢复接棒。
    CoalescedRequestCancelled,
    /// single-flight Follower 在自身 deadline 内未等到共享结果。
    CoalescedWaitTimeout,
    /// 底层 HTTP 客户端或 TLS 配置构建失败。
    ClientBuild,
    /// 调用方显式通过 [`crate::HttpResponse::error_for_status`] 或 `send_json` 要求 2xx 时，
    /// 服务端返回了非 2xx HTTP 状态码（仅保留数字状态码，不回显响应体）。
    HttpStatus {
        /// 服务端返回的非 2xx HTTP 状态码。
        status: u16,
    },
}

impl fmt::Display for HttpError {
    /// 仅格式化固定英文分类与非敏感数值元数据，绝不回显 URL、Header、正文或第三方错误文本。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { field } => {
                write!(formatter, "invalid HTTP configuration: {field}")
            }
            Self::InvalidRequest { field } => write!(formatter, "invalid HTTP request: {field}"),
            Self::InvalidUrl => formatter.write_str("invalid HTTP URL"),
            Self::InvalidHeaderName => formatter.write_str("invalid HTTP header name"),
            Self::InvalidHeaderValue => formatter.write_str("invalid HTTP header value"),
            Self::HeaderLimitExceeded => formatter.write_str("HTTP header limits exceeded"),
            Self::DuplicateSensitiveHeader => {
                formatter.write_str("sensitive HTTP header cannot be duplicated")
            }
            Self::RequestBodyTooLarge { limit } => {
                write!(formatter, "HTTP request body exceeds {limit} bytes")
            }
            Self::ResponseTooLarge { limit } => {
                write!(formatter, "HTTP response body exceeds {limit} bytes")
            }
            Self::InvalidUtf8 => formatter.write_str("HTTP response body is not valid UTF-8"),
            Self::JsonSerialize => formatter.write_str("failed to serialize HTTP JSON body"),
            Self::QuerySerialize => formatter.write_str("failed to serialize HTTP query"),
            Self::FormSerialize => formatter.write_str("failed to serialize HTTP form body"),
            Self::JsonDeserialize => {
                formatter.write_str("failed to deserialize HTTP JSON response")
            }
            Self::TooManyRedirects { limit } => {
                write!(formatter, "HTTP redirects exceeded limit of {limit}")
            }
            Self::Transport {
                kind,
                attempts,
                exhausted,
            } => write!(
                formatter,
                "HTTP transport failed ({kind:?}, attempts={attempts}, exhausted={exhausted})"
            ),
            Self::RuntimeRequired => formatter.write_str("HTTP async API requires a Tokio runtime"),
            Self::BlockingInAsyncRuntime => {
                formatter.write_str("blocking HTTP API cannot run in a Tokio runtime")
            }
            Self::CoalescedRequestCancelled => {
                formatter.write_str("coalesced HTTP request was cancelled")
            }
            Self::CoalescedWaitTimeout => {
                formatter.write_str("coalesced HTTP request wait timed out")
            }
            Self::ClientBuild => formatter.write_str("failed to build HTTP client"),
            Self::HttpStatus { status } => write!(formatter, "unexpected HTTP status {status}"),
        }
    }
}

impl Error for HttpError {}

impl ErrorMeta for HttpError {
    /// 返回跨子包统一的稳定错误分类。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::InvalidConfig { .. }
            | Self::ClientBuild
            | Self::RuntimeRequired
            | Self::BlockingInAsyncRuntime => ErrorCategory::Config,
            Self::InvalidRequest { .. }
            | Self::InvalidUrl
            | Self::InvalidHeaderName
            | Self::InvalidHeaderValue
            | Self::HeaderLimitExceeded
            | Self::DuplicateSensitiveHeader
            | Self::RequestBodyTooLarge { .. }
            | Self::TooManyRedirects { .. } => ErrorCategory::InvalidInput,
            Self::ResponseTooLarge { .. }
            | Self::InvalidUtf8
            | Self::JsonSerialize
            | Self::QuerySerialize
            | Self::FormSerialize
            | Self::JsonDeserialize => ErrorCategory::Codec,
            Self::Transport {
                kind: HttpTransportErrorKind::Timeout,
                ..
            }
            | Self::CoalescedWaitTimeout => ErrorCategory::Timeout,
            Self::Transport {
                kind: HttpTransportErrorKind::Tls,
                ..
            } => ErrorCategory::Auth,
            Self::Transport { .. } | Self::CoalescedRequestCancelled => ErrorCategory::Unavailable,
            Self::HttpStatus { status } => match *status {
                401 | 403 => ErrorCategory::Auth,
                408 | 504 => ErrorCategory::Timeout,
                409 => ErrorCategory::Conflict,
                429 => ErrorCategory::RateLimited,
                500..=599 => ErrorCategory::Unavailable,
                _ => ErrorCategory::InvalidInput,
            },
        }
    }

    /// 返回用于日志、指标与告警的稳定小写蛇形脱敏错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidConfig { .. } => "http_invalid_config",
            Self::InvalidRequest { .. } => "http_invalid_request",
            Self::InvalidUrl => "http_invalid_url",
            Self::InvalidHeaderName => "http_invalid_header_name",
            Self::InvalidHeaderValue => "http_invalid_header_value",
            Self::HeaderLimitExceeded => "http_header_limit_exceeded",
            Self::DuplicateSensitiveHeader => "http_duplicate_sensitive_header",
            Self::RequestBodyTooLarge { .. } => "http_request_body_too_large",
            Self::ResponseTooLarge { .. } => "http_response_too_large",
            Self::InvalidUtf8 => "http_invalid_utf8",
            Self::JsonSerialize => "http_json_serialize",
            Self::QuerySerialize => "http_query_serialize",
            Self::FormSerialize => "http_form_serialize",
            Self::JsonDeserialize => "http_json_deserialize",
            Self::TooManyRedirects { .. } => "http_too_many_redirects",
            Self::Transport { kind, .. } => match kind {
                HttpTransportErrorKind::Connection => "http_transport_connection",
                HttpTransportErrorKind::Timeout => "http_transport_timeout",
                HttpTransportErrorKind::Tls => "http_transport_tls",
                HttpTransportErrorKind::Protocol => "http_transport_protocol",
                HttpTransportErrorKind::Other => "http_transport_other",
            },
            Self::RuntimeRequired => "http_runtime_required",
            Self::BlockingInAsyncRuntime => "http_blocking_in_async_runtime",
            Self::CoalescedRequestCancelled => "http_coalesced_request_cancelled",
            Self::CoalescedWaitTimeout => "http_coalesced_wait_timeout",
            Self::ClientBuild => "http_client_build",
            Self::HttpStatus { .. } => "http_status_error",
        }
    }

    /// 仅将连接、超时与单飞取消/等待超时标记为具备重试语义；TLS 认证、协议与参数错误不可自动重试。
    fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Transport {
                kind: HttpTransportErrorKind::Connection | HttpTransportErrorKind::Timeout,
                ..
            } | Self::CoalescedRequestCancelled
                | Self::CoalescedWaitTimeout
                | Self::HttpStatus {
                    status: 408 | 429 | 500 | 502 | 503 | 504,
                }
        )
    }
}
