//! Redis 客户端与失效队列的惰性计时与脱敏观测适配。
//!
//! 统一复用 [`axutils_core::telemetry::maybe_start_timer!`] 执行 `Level::WARN` 门控惰性计时；
//! 所有事件仅携带固定操作名、拓扑标签、[`ErrorMeta`] 分类/错误码及耗时，绝不泄露连接
//! 端点、认证凭据、key、field、值或服务端原始响应。

use std::time::Instant;

use axutils_core::telemetry::maybe_start_timer;
#[cfg(feature = "tracing")]
use axutils_core::{error::ErrorMeta, telemetry::elapsed_ms};

use crate::error::RedisError;

/// 按 `axutils::redis` 目标与 `Level::WARN` 门控惰性启动单调时钟。
#[inline]
pub(crate) fn start_timer() -> Option<Instant> {
    maybe_start_timer!("axutils::redis")
}

/// 记录单条同步或异步 Redis 命令执行结果（成功 `DEBUG`，失败 `WARN`）。
pub(crate) fn record_command<T>(
    mode: &'static str,
    backend: &'static str,
    result: &Result<T, RedisError>,
    connection_discarded: bool,
    started: Option<Instant>,
) {
    #[cfg(feature = "tracing")]
    match result {
        Ok(_) => tracing::debug!(
            target: "axutils::redis",
            operation = "command",
            mode,
            backend,
            outcome = "success",
            connection_discarded,
            duration_ms = elapsed_ms(started),
        ),
        Err(error) => tracing::warn!(
            target: "axutils::redis",
            operation = "command",
            mode,
            backend,
            outcome = "error",
            error_category = error.category().as_str(),
            error_code = error.error_code(),
            connection_discarded,
            duration_ms = elapsed_ms(started),
        ),
    }
    #[cfg(not(feature = "tracing"))]
    let _ = (mode, backend, result, connection_discarded, started);
}

/// 记录异步连接建立或首连握手结果。
#[cfg(feature = "async")]
pub(crate) fn record_connection(
    operation: &'static str,
    backend: &'static str,
    outcome: &'static str,
    error: Option<&RedisError>,
    started: Option<Instant>,
) {
    #[cfg(feature = "tracing")]
    match error {
        Some(error) => tracing::warn!(
            target: "axutils::redis",
            operation,
            backend,
            outcome,
            error_category = error.category().as_str(),
            error_code = error.error_code(),
            duration_ms = elapsed_ms(started),
        ),
        None => tracing::debug!(
            target: "axutils::redis",
            operation,
            backend,
            outcome,
            duration_ms = elapsed_ms(started),
        ),
    }
    #[cfg(not(feature = "tracing"))]
    let _ = (operation, backend, outcome, error, started);
}

/// 记录失效队列的固定告警事件与受影响条目计数（绝不输出缓存键或服务端文本）。
#[cfg(feature = "invalidation")]
pub(crate) fn record_invalidation(event: &'static str, count: usize, error: Option<&RedisError>) {
    #[cfg(feature = "tracing")]
    tracing::warn!(
        target: "axutils::redis",
        operation = "cache_invalidation",
        event,
        count,
        error_category = error.map(|err| err.category().as_str()),
        error_code = error.map(ErrorMeta::error_code),
    );
    #[cfg(not(feature = "tracing"))]
    let _ = (event, count, error);
}
