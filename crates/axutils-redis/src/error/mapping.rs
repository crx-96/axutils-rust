//! 上游驱动错误分类映射、连接淘汰判定与 [`ErrorMeta`] 跨子包元信息实现。

use axutils_core::error::{ErrorCategory, ErrorMeta};
#[cfg(any(feature = "sync", feature = "async"))]
use redis::{ErrorKind, RedisError as UpstreamRedisError, ServerErrorKind};

use super::{RedisError, RedisTransportErrorKind};

#[cfg(any(feature = "sync", feature = "async"))]
impl RedisError {
    /// 将单条命令或建连错误映射为脱敏的固定分类。
    pub(crate) fn from_upstream(error: &UpstreamRedisError) -> Self {
        if error.code().is_some_and(is_cross_slot_code) {
            return Self::CrossSlot;
        }
        if error.is_timeout() {
            return Self::Transport(RedisTransportErrorKind::Timeout);
        }

        match error.kind() {
            ErrorKind::AuthenticationFailed => {
                Self::Transport(RedisTransportErrorKind::Authentication)
            }
            ErrorKind::Parse | ErrorKind::UnexpectedReturnType | ErrorKind::RESP3NotSupported => {
                Self::Transport(RedisTransportErrorKind::Protocol)
            }
            ErrorKind::Server(_) | ErrorKind::Extension => {
                Self::Transport(RedisTransportErrorKind::Server)
            }
            ErrorKind::Io => Self::Transport(RedisTransportErrorKind::Network),
            ErrorKind::ClusterConnectionNotFound => {
                Self::Transport(RedisTransportErrorKind::Connection)
            }
            _ => Self::Transport(RedisTransportErrorKind::Other),
        }
    }

    /// 识别直接返回或导致事务中止的跨槽错误，其余失败统一归类为 [`Self::TransactionFailed`]。
    pub(crate) fn transaction_failure(error: UpstreamRedisError) -> Self {
        if error.code().is_some_and(is_cross_slot_code) {
            return Self::CrossSlot;
        }
        // 驱动将入队失败包装为 EXECABORT，具体命令错误码仅保存在子错误列表中。
        if error.kind() == ErrorKind::Server(ServerErrorKind::ExecAbort)
            && error
                .into_server_errors()
                .is_some_and(|errors| errors.iter().any(|(_, err)| is_cross_slot_code(err.code())))
        {
            Self::CrossSlot
        } else {
            Self::TransactionFailed
        }
    }

    /// 判断本次命令/事务错误是否意味着连接协议边界不可靠，需要淘汰而不再放回连接池。
    ///
    /// 完整读取到响应的普通服务端错误（如 WRONGTYPE、NOSCRIPT、CROSSSLOT）可安全复用连接；
    /// 已关闭或发生连接/网络/协议/超时故障的连接必须丢弃。
    pub(crate) fn should_discard_connection(&self, is_open: bool) -> bool {
        !is_open
            || matches!(
                self,
                Self::Transport(
                    RedisTransportErrorKind::Connection
                        | RedisTransportErrorKind::Network
                        | RedisTransportErrorKind::Protocol
                        | RedisTransportErrorKind::Timeout
                )
            )
    }
}

/// 按 ASCII 忽略大小写匹配完整服务端错误码，错误正文不参与分类。
#[cfg(any(feature = "sync", feature = "async"))]
fn is_cross_slot_code(code: &str) -> bool {
    code.eq_ignore_ascii_case("CROSSSLOT")
}

impl ErrorMeta for RedisError {
    /// 将 Redis 领域错误映射为跨子包统一的 [`ErrorCategory`]。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::InvalidConfig { .. } | Self::UnsupportedMode => ErrorCategory::Config,
            Self::InvalidKey
            | Self::InvalidField
            | Self::InvalidScript
            | Self::ValueTooLarge { .. }
            | Self::CrossSlot => ErrorCategory::InvalidInput,
            Self::ResponseTooLarge { .. }
            | Self::CollectionTooLarge { .. }
            | Self::Serialize
            | Self::Deserialize => ErrorCategory::Codec,
            Self::Transport(RedisTransportErrorKind::Authentication) => ErrorCategory::Auth,
            Self::Transport(RedisTransportErrorKind::Timeout) | Self::Timeout => {
                ErrorCategory::Timeout
            }
            Self::Transport(RedisTransportErrorKind::Protocol) => ErrorCategory::Codec,
            Self::Transport(RedisTransportErrorKind::Connection) => ErrorCategory::Unavailable,
            Self::Transport(RedisTransportErrorKind::Network) => ErrorCategory::Io,
            Self::Transport(RedisTransportErrorKind::Server | RedisTransportErrorKind::Other) => {
                ErrorCategory::Internal
            }
            Self::Pool | Self::RuntimeRequired => ErrorCategory::Unavailable,
            Self::TransactionFailed => ErrorCategory::Conflict,
        }
    }

    /// 返回稳定、脱敏的蛇形错误码，供观测事件与策略路由复用。
    fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidConfig { .. } => "redis_invalid_config",
            Self::InvalidKey => "redis_invalid_key",
            Self::InvalidField => "redis_invalid_field",
            Self::InvalidScript => "redis_invalid_script",
            Self::ValueTooLarge { .. } => "redis_value_too_large",
            Self::ResponseTooLarge { .. } => "redis_response_too_large",
            Self::CollectionTooLarge { .. } => "redis_collection_too_large",
            Self::Serialize => "redis_serialize",
            Self::Deserialize => "redis_deserialize",
            Self::Transport(kind) => match kind {
                RedisTransportErrorKind::Connection => "redis_transport_connection",
                RedisTransportErrorKind::Authentication => "redis_transport_authentication",
                RedisTransportErrorKind::Timeout => "redis_transport_timeout",
                RedisTransportErrorKind::Protocol => "redis_transport_protocol",
                RedisTransportErrorKind::Server => "redis_transport_server",
                RedisTransportErrorKind::Network => "redis_transport_network",
                RedisTransportErrorKind::Other => "redis_transport_other",
            },
            Self::Pool => "redis_pool",
            Self::Timeout => "redis_timeout",
            Self::RuntimeRequired => "redis_runtime_required",
            Self::TransactionFailed => "redis_transaction_failed",
            Self::UnsupportedMode => "redis_unsupported_mode",
            Self::CrossSlot => "redis_cross_slot",
        }
    }

    /// 仅将瞬态连接、网络、超时与池暂不可用判为可重试；缺少 runtime 与业务错误不可重试。
    fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Timeout
                | Self::Pool
                | Self::Transport(
                    RedisTransportErrorKind::Connection
                        | RedisTransportErrorKind::Timeout
                        | RedisTransportErrorKind::Network
                )
        )
    }

    /// 判断当前错误是否属于超时分类（含本地池等待超时与传输读写超时）。
    fn is_timeout(&self) -> bool {
        matches!(
            self,
            Self::Timeout | Self::Transport(RedisTransportErrorKind::Timeout)
        )
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use axutils_core::error::{ErrorCategory, ErrorMeta};
    #[cfg(any(feature = "sync", feature = "async"))]
    use redis::{
        ErrorKind, RedisError as UpstreamRedisError, ServerErrorKind, make_extension_error,
    };

    use super::{RedisError, RedisTransportErrorKind};

    #[test]
    fn error_meta_and_redaction_cover_all_variants() {
        let cases = [
            (
                RedisError::InvalidConfig { field: "url" },
                ErrorCategory::Config,
                "redis_invalid_config",
                false,
                false,
            ),
            (
                RedisError::InvalidKey,
                ErrorCategory::InvalidInput,
                "redis_invalid_key",
                false,
                false,
            ),
            (
                RedisError::InvalidField,
                ErrorCategory::InvalidInput,
                "redis_invalid_field",
                false,
                false,
            ),
            (
                RedisError::InvalidScript,
                ErrorCategory::InvalidInput,
                "redis_invalid_script",
                false,
                false,
            ),
            (
                RedisError::ValueTooLarge { limit: 4 },
                ErrorCategory::InvalidInput,
                "redis_value_too_large",
                false,
                false,
            ),
            (
                RedisError::ResponseTooLarge { limit: 8 },
                ErrorCategory::Codec,
                "redis_response_too_large",
                false,
                false,
            ),
            (
                RedisError::CollectionTooLarge { limit: 16 },
                ErrorCategory::Codec,
                "redis_collection_too_large",
                false,
                false,
            ),
            (
                RedisError::Serialize,
                ErrorCategory::Codec,
                "redis_serialize",
                false,
                false,
            ),
            (
                RedisError::Deserialize,
                ErrorCategory::Codec,
                "redis_deserialize",
                false,
                false,
            ),
            (
                RedisError::Transport(RedisTransportErrorKind::Connection),
                ErrorCategory::Unavailable,
                "redis_transport_connection",
                true,
                false,
            ),
            (
                RedisError::Transport(RedisTransportErrorKind::Authentication),
                ErrorCategory::Auth,
                "redis_transport_authentication",
                false,
                false,
            ),
            (
                RedisError::Transport(RedisTransportErrorKind::Timeout),
                ErrorCategory::Timeout,
                "redis_transport_timeout",
                true,
                true,
            ),
            (
                RedisError::Transport(RedisTransportErrorKind::Protocol),
                ErrorCategory::Codec,
                "redis_transport_protocol",
                false,
                false,
            ),
            (
                RedisError::Transport(RedisTransportErrorKind::Server),
                ErrorCategory::Internal,
                "redis_transport_server",
                false,
                false,
            ),
            (
                RedisError::Transport(RedisTransportErrorKind::Network),
                ErrorCategory::Io,
                "redis_transport_network",
                true,
                false,
            ),
            (
                RedisError::Transport(RedisTransportErrorKind::Other),
                ErrorCategory::Internal,
                "redis_transport_other",
                false,
                false,
            ),
            (
                RedisError::Pool,
                ErrorCategory::Unavailable,
                "redis_pool",
                true,
                false,
            ),
            (
                RedisError::Timeout,
                ErrorCategory::Timeout,
                "redis_timeout",
                true,
                true,
            ),
            (
                RedisError::RuntimeRequired,
                ErrorCategory::Unavailable,
                "redis_runtime_required",
                false,
                false,
            ),
            (
                RedisError::TransactionFailed,
                ErrorCategory::Conflict,
                "redis_transaction_failed",
                false,
                false,
            ),
            (
                RedisError::UnsupportedMode,
                ErrorCategory::Config,
                "redis_unsupported_mode",
                false,
                false,
            ),
            (
                RedisError::CrossSlot,
                ErrorCategory::InvalidInput,
                "redis_cross_slot",
                false,
                false,
            ),
        ];

        for (err, expected_cat, expected_code, retryable, timeout) in cases {
            assert_eq!(err.category(), expected_cat);
            assert_eq!(err.error_code(), expected_code);
            assert_eq!(err.is_retryable(), retryable);
            assert_eq!(err.is_timeout(), timeout);
            assert!(err.source().is_none());
            let text = format!("{err} {err:?}");
            assert!(!text.contains("redis://"));
            assert!(!text.contains("password"));
        }
    }

    #[cfg(any(feature = "sync", feature = "async"))]
    #[test]
    fn maps_upstream_errors_and_cross_slot_accurately() {
        for upstream in [
            UpstreamRedisError::from((
                ErrorKind::Server(ServerErrorKind::CrossSlot),
                "server error",
            )),
            make_extension_error("CrossSlot".to_owned(), None),
        ] {
            assert_eq!(RedisError::from_upstream(&upstream), RedisError::CrossSlot);
            assert_eq!(
                RedisError::transaction_failure(upstream),
                RedisError::CrossSlot
            );
        }

        let resp_err = UpstreamRedisError::from((
            ErrorKind::Server(ServerErrorKind::ResponseError),
            "server error",
            "script mentions CROSSSLOT".to_owned(),
        ));
        assert_eq!(
            RedisError::from_upstream(&resp_err),
            RedisError::Transport(RedisTransportErrorKind::Server)
        );
        assert_eq!(
            RedisError::transaction_failure(resp_err),
            RedisError::TransactionFailed
        );

        let cluster = UpstreamRedisError::from((
            ErrorKind::ClusterConnectionNotFound,
            "cluster connection unavailable",
        ));
        assert_eq!(
            RedisError::from_upstream(&cluster),
            RedisError::Transport(RedisTransportErrorKind::Connection)
        );

        let resp3 =
            UpstreamRedisError::from((ErrorKind::RESP3NotSupported, "RESP3 is not supported"));
        assert_eq!(
            RedisError::from_upstream(&resp3),
            RedisError::Transport(RedisTransportErrorKind::Protocol)
        );
    }
}
