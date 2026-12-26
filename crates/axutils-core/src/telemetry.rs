//! 惰性计时门控与全工作区共用的脱敏观测事件宏。
//!
//! 当未启用 `tracing` feature 时，[`maybe_start_timer!`] 与 [`record_operation_event!`]
//! 退化为零开销 no-op；启用 `tracing` feature 后，[`maybe_start_timer!`] 先通过
//! `tracing::enabled!(target: ..., Level::WARN)` 门控，仅在当前订阅者关注该目标事件时
//! 才读取单调时钟，避免无订阅者或高过滤级别下的无效时钟系统调用。

use std::time::{Duration, Instant};

/// 供本包导出的宏在下游 crate 展开时引用的内部重导出模块，不构成稳定公共 API。
#[cfg(feature = "tracing")]
#[doc(hidden)]
pub mod __private {
    pub use tracing;
}

/// 将起始时间点到当前时刻的耗时转换为饱和的毫秒数。
pub fn duration_ms(start: Instant) -> u64 {
    duration_to_ms(start.elapsed())
}

/// 将 [`Duration`] 转换为饱和的毫秒数，避免极长时长转 `u64` 溢出。
pub fn duration_to_ms(duration: Duration) -> u64 {
    duration.as_millis().min(u64::MAX as u128) as u64
}

/// 根据惰性计时结果计算耗时毫秒数；未启动计时（`None`）时返回 `0`。
pub fn elapsed_ms(started: Option<Instant>) -> u64 {
    started.map_or(0, duration_ms)
}

/// 按目标与 `WARN` 级别门控的惰性计时启动宏。
///
/// - 未启用 `tracing` feature 时：固定返回 `Option::<Instant>::None`，零运行时开销；
/// - 启用 `tracing` feature 时：先检查 `tracing::enabled!(target: $target, Level::WARN)`，
///   仅在启用观测时调用 [`Instant::now`] 返回 `Some(Instant)`，否则返回 `None`。
/// - 也可显式传入第二个级别参数，例如 `maybe_start_timer!("axutils::http", tracing::Level::DEBUG)`。
#[cfg(feature = "tracing")]
#[macro_export]
macro_rules! maybe_start_timer {
    ($target:literal) => {
        if $crate::telemetry::__private::tracing::enabled!(
            target: $target,
            $crate::telemetry::__private::tracing::Level::WARN
        ) {
            ::std::option::Option::Some(::std::time::Instant::now())
        } else {
            ::std::option::Option::None
        }
    };
    ($target:literal, $level:expr) => {
        if $crate::telemetry::__private::tracing::enabled!(target: $target, $level) {
            ::std::option::Option::Some(::std::time::Instant::now())
        } else {
            ::std::option::Option::None
        }
    };
}

/// 按目标与 `WARN` 级别门控的惰性计时启动宏（未启用 `tracing` feature 时的零开销版本）。
#[cfg(not(feature = "tracing"))]
#[macro_export]
macro_rules! maybe_start_timer {
    ($target:literal) => {
        ::std::option::Option::<::std::time::Instant>::None
    };
    ($target:literal, $level:expr) => {
        ::std::option::Option::<::std::time::Instant>::None
    };
}

/// 按 [`crate::error::ErrorMeta`] 契约发射脱敏的操作结果事件（成功 `DEBUG`，失败 `WARN`）。
///
/// 参数契约：
/// - `$target`：静态日志目标字面量（如 `"axutils::http"`）；
/// - `$operation`：静态操作名字面量（如 `"client_init"`）；
/// - `$result`：操作结果借用 `&Result<T, E>`，其中错误类型 `E` 必须实现 [`crate::error::ErrorMeta`]；
/// - `$started`：由 [`maybe_start_timer!`] 返回的 `Option<Instant>`。
///
/// 失败路径仅记录稳定脱敏字段 `error_category` 与 `error_code`，绝不记录 `Display`/`Debug`
/// 明文。未启用 `tracing` feature 时静默消费参数，无任何运行时开销。
#[cfg(feature = "tracing")]
#[macro_export]
macro_rules! record_operation_event {
    ($target:literal, $operation:literal, $result:expr, $started:expr $(,)?) => {
        match $result {
            ::std::result::Result::Ok(_) => {
                $crate::telemetry::__private::tracing::debug!(
                    target: $target,
                    operation = $operation,
                    outcome = "success",
                    duration_ms = $crate::telemetry::elapsed_ms($started),
                );
            }
            ::std::result::Result::Err(error) => {
                $crate::telemetry::__private::tracing::warn!(
                    target: $target,
                    operation = $operation,
                    outcome = "error",
                    error_category = $crate::error::ErrorMeta::category(error).as_str(),
                    error_code = $crate::error::ErrorMeta::error_code(error),
                    duration_ms = $crate::telemetry::elapsed_ms($started),
                );
            }
        }
    };
}

/// 按 [`crate::error::ErrorMeta`] 契约发射脱敏操作结果事件（未启用 `tracing` 时的 no-op 版本）。
///
/// `$result` 应传入 `&Result<T, E>`（`E: crate::error::ErrorMeta`），`$started` 应传入
/// `Option<Instant>`；未启用 `tracing` feature 时仅静默消费参数。
#[cfg(not(feature = "tracing"))]
#[macro_export]
macro_rules! record_operation_event {
    ($target:literal, $operation:literal, $result:expr, $started:expr $(,)?) => {
        let _ = ($result, $started);
    };
}

pub use crate::{maybe_start_timer, record_operation_event};
