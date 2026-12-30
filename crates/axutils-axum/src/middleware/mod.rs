//! Axum 中间件适配层。
//!
//! - 默认特性提供路由级超时 [`RouteTimeoutLayer`]（[`route_timeout_layer`]）、
//!   [`TimeoutStatus`] 与正文替换保头辅助 [`preserve_headers_after_body_replacement`]；
//! - `tower` 提供可组合 fail-fast 503 并发限制 [`ConcurrencyLimitLayer`]
//!   （[`concurrency_limit_layer`]）；
//! - `tower-http` 提供有界 CORS 配置 [`AxumCorsConfig`] / [`CorsOrigin`]、请求体限额、
//!   `catch-panic`、RequestId 与脱敏 HTTP 跟踪；
//! - `governor` 提供可组合 IP 限流 [`ConfiguredGovernorLayer`]、[`ConfiguredIpKeyExtractor`]、
//!   [`IpSource`]、请求驱动后台清理 [`GovernorCleanupLayer`] 与停机句柄 [`GovernorCleanupHandle`]。

mod route_timeout;
pub use route_timeout::{
    RouteTimeoutLayer, RouteTimeoutService, TimeoutStatus, preserve_headers_after_body_replacement,
    route_timeout_layer,
};

#[cfg(feature = "tower-http")]
mod cors_support;
#[cfg(feature = "tower-http")]
mod tower_http_support;
#[cfg(feature = "tower-http")]
#[cfg_attr(docsrs, doc(cfg(feature = "tower-http")))]
pub use cors_support::{AxumCorsConfig, CorsOrigin};
#[cfg(feature = "tower-http")]
#[cfg_attr(docsrs, doc(cfg(feature = "tower-http")))]
pub use tower_http_support::request_id;

#[cfg(feature = "governor")]
mod governor_cleanup;
#[cfg(feature = "governor")]
mod governor_key;
#[cfg(feature = "governor")]
mod governor_support;
#[cfg(feature = "governor")]
#[cfg_attr(docsrs, doc(cfg(feature = "governor")))]
pub use governor_cleanup::{GovernorCleanupHandle, GovernorCleanupLayer, GovernorCleanupService};
#[cfg(feature = "governor")]
#[cfg_attr(docsrs, doc(cfg(feature = "governor")))]
pub use governor_key::{ConfiguredIpKeyExtractor, IpSource};
#[cfg(feature = "governor")]
pub(crate) use governor_support::GovernorCleanupGuard;
#[cfg(feature = "governor")]
#[cfg_attr(docsrs, doc(cfg(feature = "governor")))]
pub use governor_support::{
    ConfiguredGovernorLayer, ConfiguredGovernorService, governor_layer,
    governor_layer_with_cleanup_interval,
};

#[cfg(feature = "tower")]
mod tower_support;
#[cfg(feature = "tower")]
#[cfg_attr(docsrs, doc(cfg(feature = "tower")))]
pub use tower_support::{ConcurrencyLimitLayer, ConcurrencyLimitService, concurrency_limit_layer};
