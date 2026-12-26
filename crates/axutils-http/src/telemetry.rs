//! 基于 `axutils-core::telemetry::maybe_start_timer!` 的 HTTP 脱敏观测封装。
//!
//! 未启用 `tracing` feature 时全部函数退化为零开销空操作；启用 `tracing` feature 后，
//! 仅记录操作名、传输模式、脱敏方法标签、HTTP 状态码、错误分类/错误码、尝试次数与耗时，
//! 绝不记录 URL、Header、请求体或响应体原文。

#![cfg_attr(not(any(feature = "sync", feature = "async")), allow(dead_code))]

use std::time::{Duration, Instant};

use axutils_core::telemetry::maybe_start_timer;

use crate::method::HttpMethod;
#[cfg(any(feature = "sync", feature = "async"))]
use crate::{error::HttpError, response::HttpResponse};

/// 按 `axutils::http` 目标与 `WARN` 门控惰性启动单调计时器。
#[inline]
pub(crate) fn start_timer() -> Option<Instant> {
    maybe_start_timer!("axutils::http")
}

/// 记录一次 HTTP 请求的脱敏完成事件（成功 2xx 为 `DEBUG`，非 2xx 或失败为 `WARN`）。
#[cfg(any(feature = "sync", feature = "async"))]
#[inline]
pub(crate) fn record_completion(
    mode: &'static str,
    result: &Result<HttpResponse, HttpError>,
    started: Option<Instant>,
) {
    #[cfg(feature = "tracing")]
    {
        use axutils_core::{error::ErrorMeta, telemetry::elapsed_ms};

        match result {
            Ok(response) if response.is_success() => {
                tracing::debug!(
                    target: "axutils::http",
                    operation = "request_complete",
                    mode,
                    outcome = "success",
                    status = response.status(),
                    attempts = response.attempts(),
                    duration_ms = elapsed_ms(started),
                );
            }
            Ok(response) => {
                tracing::warn!(
                    target: "axutils::http",
                    operation = "request_complete",
                    mode,
                    outcome = "http_status",
                    status = response.status(),
                    attempts = response.attempts(),
                    duration_ms = elapsed_ms(started),
                );
            }
            Err(error) => {
                tracing::warn!(
                    target: "axutils::http",
                    operation = "request_complete",
                    mode,
                    outcome = "error",
                    error_category = error.category().as_str(),
                    error_code = error.error_code(),
                    duration_ms = elapsed_ms(started),
                );
            }
        }
    }
    #[cfg(not(feature = "tracing"))]
    let _ = (mode, result, started);
}

/// 记录单飞调度角色分配事件（`direct`/`cache_hit`/`follower`/`leader`/`capacity_bypass`/`leader_recovered`）。
#[inline]
pub(crate) fn record_dispatch(mode: &'static str, method: &HttpMethod, outcome: &'static str) {
    #[cfg(feature = "tracing")]
    {
        tracing::debug!(
            target: "axutils::http",
            operation = "request_dispatch",
            mode,
            method = method.telemetry_label(),
            outcome,
        );
    }
    #[cfg(not(feature = "tracing"))]
    let _ = (mode, method, outcome);
}

/// 记录一次重试退避调度或超时终止事件。
#[inline]
pub(crate) fn record_retry(
    mode: &'static str,
    retry_number: u32,
    attempts: u32,
    delay: Duration,
    outcome: &'static str,
) {
    #[cfg(feature = "tracing")]
    {
        use axutils_core::telemetry::duration_to_ms;

        tracing::debug!(
            target: "axutils::http",
            operation = "request_retry",
            mode,
            retry_number,
            attempts,
            delay_ms = duration_to_ms(delay),
            outcome,
        );
    }
    #[cfg(not(feature = "tracing"))]
    let _ = (mode, retry_number, attempts, delay, outcome);
}
