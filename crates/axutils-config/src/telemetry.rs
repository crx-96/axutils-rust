//! 基于 `axutils-core::telemetry::maybe_start_timer!` 的配置加载脱敏观测封装。
//!
//! 未启用 `tracing` feature 时全部函数退化为零开销空实现；启用时通过 `Level::WARN` 门控
//! 惰性计时，仅记录脱敏的分类、错误码与字节统计，绝不记录文件路径或配置内容。

use std::time::Instant;

use crate::{error::ConfigError, format::ConfigFormat};

/// 惰性启动配置观测计时器（未启用 `tracing` 或订阅者低于 `WARN` 时返回 `None`）。
#[inline]
pub(crate) fn start_timer() -> Option<Instant> {
    axutils_core::telemetry::maybe_start_timer!("axutils::config")
}

/// 记录配置文件有界读取事件（成功 `DEBUG`，失败 `WARN`，仅输出脱敏分类与错误码）。
#[cfg(feature = "tracing")]
pub(crate) fn record_read(
    mode: &'static str,
    max_bytes: usize,
    result: &Result<String, ConfigError>,
    started: Option<Instant>,
) {
    use axutils_core::{error::ErrorMeta, telemetry::elapsed_ms};

    match result {
        Ok(text) => tracing::debug!(
            target: "axutils::config",
            operation = "read",
            mode,
            outcome = "success",
            bytes = text.len(),
            max_bytes,
            duration_ms = elapsed_ms(started),
        ),
        Err(error) => tracing::warn!(
            target: "axutils::config",
            operation = "read",
            mode,
            outcome = "error",
            error_category = error.category().as_str(),
            error_code = error.error_code(),
            max_bytes,
            duration_ms = elapsed_ms(started),
        ),
    }
}

/// 未启用 `tracing` feature 时的零开销读取事件占位。
#[cfg(not(feature = "tracing"))]
#[inline]
pub(crate) fn record_read(
    _mode: &'static str,
    _max_bytes: usize,
    _result: &Result<String, ConfigError>,
    _started: Option<Instant>,
) {
}

/// 记录配置文本解析事件（成功 `DEBUG`，失败 `WARN`，仅输出脱敏分类与错误码）。
#[cfg(feature = "tracing")]
pub(crate) fn record_parse<T>(
    format: ConfigFormat,
    bytes: usize,
    result: &Result<T, ConfigError>,
    started: Option<Instant>,
) {
    use axutils_core::{error::ErrorMeta, telemetry::elapsed_ms};

    match result {
        Ok(_) => tracing::debug!(
            target: "axutils::config",
            operation = "parse",
            format = format.as_str(),
            outcome = "success",
            bytes,
            duration_ms = elapsed_ms(started),
        ),
        Err(error) => tracing::warn!(
            target: "axutils::config",
            operation = "parse",
            format = format.as_str(),
            outcome = "error",
            error_category = error.category().as_str(),
            error_code = error.error_code(),
            bytes,
            duration_ms = elapsed_ms(started),
        ),
    }
}

/// 未启用 `tracing` feature 时的零开销解析事件占位。
#[cfg(not(feature = "tracing"))]
#[inline]
pub(crate) fn record_parse<T>(
    _format: ConfigFormat,
    _bytes: usize,
    _result: &Result<T, ConfigError>,
    _started: Option<Instant>,
) {
}
