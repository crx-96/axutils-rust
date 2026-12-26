//! SMTP 配置、消息构建与传输失败的稳定脱敏错误定义。

#[cfg(any(feature = "sync", feature = "async"))]
use std::io;
use std::{error::Error as StdError, fmt};

use axutils_core::error::{ErrorCategory, ErrorMeta};
#[cfg(any(feature = "sync", feature = "async"))]
use lettre::transport::smtp::Error as SmtpError;

/// SMTP 传输失败的稳定分类。
///
/// 分类仅保留适合日志与告警的固定标签，不包含服务端原始响应文本、主机名或凭据。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EmailTransportErrorKind {
    /// 建立 TCP 连接失败。
    Connection,
    /// TLS 握手、证书链或域名校验失败。
    Tls,
    /// SMTP 服务端拒绝认证信息。
    Authentication,
    /// 操作超时或整次发送耗尽时间预算。
    Timeout,
    /// SMTP 服务端返回非预期拒绝响应。
    SmtpResponse,
    /// 底层网络 I/O 失败且无法进一步归类。
    Network,
    /// 客户端状态错误或缺少 Tokio runtime 上下文。
    Client,
    /// 连接池或信号量已关闭。
    Shutdown,
}

impl fmt::Display for EmailTransportErrorKind {
    /// 输出稳定的小写标签，不含任何服务端动态文本。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Connection => "connection",
            Self::Tls => "tls",
            Self::Authentication => "authentication",
            Self::Timeout => "timeout",
            Self::SmtpResponse => "smtp response",
            Self::Network => "network",
            Self::Client => "client",
            Self::Shutdown => "connection pool shutdown",
        };
        formatter.write_str(label)
    }
}

/// 邮件配置校验、消息构建与 SMTP 传输错误。
///
/// 本枚举全链路脱敏：[`fmt::Display`]、[`fmt::Debug`] 与 [`StdError::source`] 均不暴露
/// 账号、密码、收发件人地址、邮件主题、正文、附件名、SMTP 主机名或底层 `lettre`/TLS 错误链。
#[derive(Clone, Copy, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub enum EmailError {
    /// 配置字段不符合格式或资源上限约束。
    InvalidConfig {
        /// 稳定配置字段类别名。
        field: &'static str,
    },
    /// 邮件消息字段不符合格式或资源上限约束。
    InvalidMessage {
        /// 稳定消息字段类别名。
        field: &'static str,
    },
    /// 某个收件人（含 `to`、`cc`、`bcc`）格式无效或超出上限。
    InvalidRecipient {
        /// 收件人在对应列表中的零基索引，不回显地址内容。
        index: usize,
    },
    /// 某个附件的文件名、MIME 类型或大小不合法。
    InvalidAttachment {
        /// 附件在输入列表中的零基索引。
        index: usize,
        /// 触发校验失败的固定字段名。
        field: &'static str,
    },
    /// `lettre` 拒绝构建已通过本地校验的 MIME 消息结构。
    MessageBuild,
    /// SMTP、TLS 或底层网络传输失败。
    Transport(EmailTransportErrorKind),
}

impl EmailError {
    /// 构造仅携带稳定字段名的配置错误。
    pub(crate) const fn invalid_config(field: &'static str) -> Self {
        Self::InvalidConfig { field }
    }

    /// 构造仅携带稳定字段名的消息错误。
    pub(crate) const fn invalid_message(field: &'static str) -> Self {
        Self::InvalidMessage { field }
    }

    /// 将同步 SMTP 传输错误映射为脱敏分类，并将阻塞套接字 `WouldBlock` 识别为超时。
    #[cfg(feature = "sync")]
    pub(crate) fn from_sync_smtp(error: &SmtpError) -> Self {
        if has_io_kind(error, |kind| kind == io::ErrorKind::WouldBlock) {
            Self::Transport(EmailTransportErrorKind::Timeout)
        } else {
            Self::from_smtp(error)
        }
    }

    /// 从 `lettre` 错误提取稳定分类，彻底丢弃服务端文本与错误链。
    #[cfg(any(feature = "sync", feature = "async"))]
    pub(crate) fn from_smtp(error: &SmtpError) -> Self {
        let kind = if error.is_timeout() {
            EmailTransportErrorKind::Timeout
        } else if error.is_tls() {
            EmailTransportErrorKind::Tls
        } else if error.is_transport_shutdown() {
            EmailTransportErrorKind::Shutdown
        } else if let Some(status) = error.status() {
            classify_response_status(status.into())
        } else if error.is_response() {
            EmailTransportErrorKind::SmtpResponse
        } else if error.is_client() {
            EmailTransportErrorKind::Client
        } else if has_io_kind(error, |kind| {
            matches!(
                kind,
                io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::NotConnected
                    | io::ErrorKind::AddrNotAvailable
                    | io::ErrorKind::AddrInUse
            )
        }) {
            EmailTransportErrorKind::Connection
        } else {
            EmailTransportErrorKind::Network
        };

        Self::Transport(kind)
    }
}

/// 将已知 SMTP 认证状态码归类为认证失败，其余响应码归类为一般响应错误。
#[cfg(any(feature = "sync", feature = "async", test))]
fn classify_response_status(status: u16) -> EmailTransportErrorKind {
    if matches!(status, 432 | 454 | 530 | 534 | 535) {
        EmailTransportErrorKind::Authentication
    } else {
        EmailTransportErrorKind::SmtpResponse
    }
}

/// 仅沿错误链检查 `io::ErrorKind`，绝不读取或记录底层错误文本。
#[cfg(any(feature = "sync", feature = "async"))]
fn has_io_kind(error: &SmtpError, matches_kind: impl Fn(io::ErrorKind) -> bool) -> bool {
    let mut source = StdError::source(error);
    while let Some(current) = source {
        if current
            .downcast_ref::<io::Error>()
            .is_some_and(|error| matches_kind(error.kind()))
        {
            return true;
        }
        source = current.source();
    }
    false
}

impl fmt::Debug for EmailError {
    /// 仅输出固定变体、字段名或索引，严禁回显地址、凭据或服务端响应。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { field } => formatter
                .debug_struct("EmailError::InvalidConfig")
                .field("field", field)
                .finish(),
            Self::InvalidMessage { field } => formatter
                .debug_struct("EmailError::InvalidMessage")
                .field("field", field)
                .finish(),
            Self::InvalidRecipient { index } => formatter
                .debug_struct("EmailError::InvalidRecipient")
                .field("index", index)
                .finish(),
            Self::InvalidAttachment { index, field } => formatter
                .debug_struct("EmailError::InvalidAttachment")
                .field("index", index)
                .field("field", field)
                .finish(),
            Self::MessageBuild => formatter.write_str("EmailError::MessageBuild"),
            Self::Transport(kind) => formatter
                .debug_tuple("EmailError::Transport")
                .field(kind)
                .finish(),
        }
    }
}

impl fmt::Display for EmailError {
    /// 输出脱敏后的人类可读错误描述。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { field } => {
                write!(formatter, "invalid email configuration field: {field}")
            }
            Self::InvalidMessage { field } => {
                write!(formatter, "invalid email message field: {field}")
            }
            Self::InvalidRecipient { index } => {
                write!(formatter, "invalid email recipient at index {index}")
            }
            Self::InvalidAttachment { index, field } => {
                write!(formatter, "invalid email attachment {index} field: {field}")
            }
            Self::MessageBuild => formatter.write_str("email message could not be built"),
            Self::Transport(kind) => write!(formatter, "email transport failed: {kind}"),
        }
    }
}

impl StdError for EmailError {}

impl ErrorMeta for EmailError {
    /// 返回当前邮件错误对应的高层稳定分类。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::InvalidConfig { .. } => ErrorCategory::Config,
            Self::InvalidMessage { .. }
            | Self::InvalidRecipient { .. }
            | Self::InvalidAttachment { .. } => ErrorCategory::InvalidInput,
            Self::MessageBuild => ErrorCategory::Codec,
            Self::Transport(EmailTransportErrorKind::Timeout) => ErrorCategory::Timeout,
            Self::Transport(EmailTransportErrorKind::Authentication) => ErrorCategory::Auth,
            Self::Transport(
                EmailTransportErrorKind::Connection
                | EmailTransportErrorKind::Tls
                | EmailTransportErrorKind::Network
                | EmailTransportErrorKind::Shutdown,
            ) => ErrorCategory::Unavailable,
            Self::Transport(EmailTransportErrorKind::SmtpResponse) => ErrorCategory::Unavailable,
            Self::Transport(EmailTransportErrorKind::Client) => ErrorCategory::Internal,
        }
    }

    /// 返回当前邮件错误对应的稳定脱敏错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidConfig { .. } => "email_invalid_config",
            Self::InvalidMessage { .. } => "email_invalid_message",
            Self::InvalidRecipient { .. } => "email_invalid_recipient",
            Self::InvalidAttachment { .. } => "email_invalid_attachment",
            Self::MessageBuild => "email_message_build",
            Self::Transport(EmailTransportErrorKind::Connection) => "email_connection",
            Self::Transport(EmailTransportErrorKind::Tls) => "email_tls",
            Self::Transport(EmailTransportErrorKind::Authentication) => "email_auth",
            Self::Transport(EmailTransportErrorKind::Timeout) => "email_timeout",
            Self::Transport(EmailTransportErrorKind::SmtpResponse) => "email_smtp_response",
            Self::Transport(EmailTransportErrorKind::Network) => "email_network",
            Self::Transport(EmailTransportErrorKind::Client) => "email_client",
            Self::Transport(EmailTransportErrorKind::Shutdown) => "email_shutdown",
        }
    }

    /// 仅对瞬时网络/连接/超时故障标记为可重试，避免对 TLS、永久退信或池关闭死循环重试。
    fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Transport(
                EmailTransportErrorKind::Connection
                    | EmailTransportErrorKind::Timeout
                    | EmailTransportErrorKind::Network
            )
        )
    }
}

#[cfg(test)]
mod tests {
    use super::classify_response_status;
    use crate::EmailTransportErrorKind;

    #[test]
    fn classifies_authentication_response_codes_without_network() {
        for status in [432, 454, 530, 534, 535] {
            assert_eq!(
                classify_response_status(status),
                EmailTransportErrorKind::Authentication
            );
        }
        for status in [421, 450, 550, 554] {
            assert_eq!(
                classify_response_status(status),
                EmailTransportErrorKind::SmtpResponse
            );
        }
    }
}
