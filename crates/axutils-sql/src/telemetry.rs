//! 惰性计时门控与脱敏 SQL 观测事件发射。

use std::time::Instant;

use axutils_core::maybe_start_timer;

use crate::error::SqlError;

/// 按 `axutils::sql` 目标与 `WARN` 级别门控启动单调时钟计时。
#[inline]
pub(crate) fn start_timer() -> Option<Instant> {
    maybe_start_timer!("axutils::sql")
}

/// 发射仅含固定操作名、驱动名、行数与脱敏错误码的观测事件。
#[inline]
pub(crate) fn record_result<T>(
    operation: &'static str,
    driver: &'static str,
    rows: usize,
    max_rows: usize,
    result: &Result<T, SqlError>,
    started: Option<Instant>,
) {
    #[cfg(feature = "tracing")]
    {
        use axutils_core::{error::ErrorMeta, telemetry::elapsed_ms};

        let duration_ms = elapsed_ms(started);
        match result {
            Ok(_) => {
                tracing::debug!(
                    target: "axutils::sql",
                    operation,
                    driver,
                    rows,
                    max_rows,
                    outcome = "success",
                    duration_ms,
                );
            }
            Err(error) => {
                tracing::warn!(
                    target: "axutils::sql",
                    operation,
                    driver,
                    rows,
                    max_rows,
                    outcome = "error",
                    error_category = error.category().as_str(),
                    error_code = error.error_code(),
                    duration_ms,
                );
            }
        }
    }
    #[cfg(not(feature = "tracing"))]
    let _ = (operation, driver, rows, max_rows, result, started);
}
