//! `axutils-axum`：Axum HTTP/1 服务组装、中间件安全限额与优雅停机子包。
//!
//! 本包提供类型安全的 [`AxumApp`] 应用构建器、真实挂载安全限额的 [`AxumConfig`] 与
//! [`AxumServerBuilder`]、以及支持 `drain_timeout` 排空上限与单次运行状态机的 [`AxumServer`]：
//!
//! - 默认特性：路由组装（含 `with_matched_route_layer` 立即校验）、单次运行状态机、
//!   复用 `axutils-rt` 的跨平台 OS 关闭信号监听与 `drain_timeout` 强制排空上限；
//! - `tower`：真实挂载全局并发限制与 fail-fast 503 过载保护（`max_concurrency`）；
//! - `tower-http`：真实挂载请求体上限（413，`max_body_bytes`）、服务超时（408/504，
//!   `service_timeout`）、CORS（全私有字段 `AxumCorsConfig`）、`catch-panic` 脱敏 500、
//!   RequestId 透传；组合 `tracing` 时，`AxumServerBuilder::with_request_id` 会自动以
//!   请求级 `ERROR` 级 `http_request` Span 透传 `request_id`（脱离请求的 `tokio::spawn`
//!   任务需自行调用 `.in_current_span()`），`AxumServerBuilder::with_http_trace` 额外提供
//!   脱敏 HTTP 完成日志；
//! - `governor`：按真实 peer IP 或显式声明的转发头限流（脱敏 429 + `Retry-After`），
//!   后台清理采用纯 `tokio::time` 与低频条件收缩（零 `futures-timer`）；
//! - `global`：基于 [`axutils_core::cell::GlobalCell`] 提供 `global_server` 进程级共享槽；
//! - `tracing`：通过 [`axutils_core::telemetry`] 发射脱敏生命周期与 HTTP 观测事件。
//!
//! 本包废除了 3.x 中的空壳 `AxumUtils` 与裸 `OnceLock`；[`AxumError`] 统一实现
//! [`axutils_core::error::ErrorMeta`]，且 `Display`、`Debug` 与 `Error::source()` 全链路脱敏。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

mod app;
mod config;
mod error;
mod middleware;
mod server;
mod shutdown;

pub use app::AxumApp;
pub use config::AxumConfig;
pub use error::AxumError;
#[cfg(feature = "tower-http")]
#[cfg_attr(docsrs, doc(cfg(feature = "tower-http")))]
pub use middleware::{AxumCorsConfig, CorsOrigin, TimeoutStatus};
#[cfg(feature = "global")]
#[cfg_attr(docsrs, doc(cfg(feature = "global")))]
pub use server::global_server;
pub use server::{AxumServer, AxumServerBuilder};
pub use shutdown::{ServeOutcome, ShutdownHandle, ShutdownReason};
