use std::time::Instant;

use crate::redis::{RedisError, RedisTransportErrorKind};

pub(crate) fn record_command<T>(
    mode: &'static str,
    backend: &'static str,
    result: &Result<T, RedisError>,
    connection_discarded: bool,
    started: Instant,
) {
    match result {
        Ok(_) => ::tracing::debug!(
            target: "axutils::redis",
            operation = "command",
            mode,
            backend,
            outcome = "success",
            connection_discarded,
            duration_ms = super::duration_ms(started),
        ),
        Err(error) => ::tracing::warn!(
            target: "axutils::redis",
            operation = "command",
            mode,
            backend,
            outcome = "error",
            error_kind = error_kind(error),
            connection_discarded,
            duration_ms = super::duration_ms(started),
        ),
    }
}

#[cfg(feature = "redis-async")]
pub(crate) fn record_connection(
    operation: &'static str,
    backend: &'static str,
    outcome: &'static str,
    error: Option<&RedisError>,
    started: Instant,
) {
    match error {
        Some(error) => ::tracing::warn!(
            target: "axutils::redis",
            operation,
            backend,
            outcome,
            error_kind = error_kind(error),
            duration_ms = super::duration_ms(started),
        ),
        None => ::tracing::debug!(
            target: "axutils::redis",
            operation,
            backend,
            outcome,
            duration_ms = super::duration_ms(started),
        ),
    }
}

/// 将库内 Redis 错误映射为稳定分类，供命令与失效队列事件复用，不读取原始响应。
pub(super) fn error_kind(error: &RedisError) -> &'static str {
    // 仅选择固定标签；资源上限、命令参数和连接配置不进入诊断字段。
    match error {
        RedisError::InvalidConfig { .. } => "invalid_config",
        RedisError::InvalidKey => "invalid_key",
        RedisError::InvalidField => "invalid_field",
        RedisError::ValueTooLarge { .. } => "value_too_large",
        RedisError::ResponseTooLarge { .. } => "response_too_large",
        RedisError::CollectionTooLarge { .. } => "collection_too_large",
        RedisError::Serialize => "serialize",
        RedisError::Deserialize => "deserialize",
        RedisError::Transport(kind) => match kind {
            RedisTransportErrorKind::Connection => "connection",
            RedisTransportErrorKind::Authentication => "authentication",
            RedisTransportErrorKind::Timeout => "timeout",
            RedisTransportErrorKind::Protocol => "protocol",
            RedisTransportErrorKind::Server => "server",
            RedisTransportErrorKind::Network => "network",
            RedisTransportErrorKind::Other => "transport_other",
        },
        RedisError::Pool => "pool",
        RedisError::Timeout => "timeout",
        RedisError::RuntimeRequired => "runtime_required",
        RedisError::TransactionFailed => "transaction_failed",
        RedisError::UnsupportedMode => "unsupported_mode",
        RedisError::CrossSlot => "cross_slot",
        RedisError::NotInitialized => "not_initialized",
        RedisError::AlreadyInitialized => "already_initialized",
    }
}

pub(crate) fn record_client_init(result: &Result<(), RedisError>, started: Instant) {
    match result {
        Ok(()) => ::tracing::debug!(
            target: "axutils::redis",
            operation = "client_init",
            outcome = "success",
            duration_ms = super::duration_ms(started),
        ),
        Err(error) => ::tracing::warn!(
            target: "axutils::redis",
            operation = "client_init",
            outcome = "error",
            error_kind = error_kind(error),
            duration_ms = super::duration_ms(started),
        ),
    }
}
