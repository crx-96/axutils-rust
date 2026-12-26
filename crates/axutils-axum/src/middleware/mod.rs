//! Axum 可选中间件适配层（按 `tower` / `tower-http` / `governor` 正交 feature 门控）。

#[cfg(feature = "tower-http")]
mod tower_http_support;
#[cfg(feature = "tower-http")]
pub use tower_http_support::{AxumCorsConfig, CorsOrigin, TimeoutStatus};

#[cfg(feature = "governor")]
mod governor_support;
#[cfg(feature = "governor")]
pub(crate) use governor_support::GovernorCleanupGuard;

#[cfg(feature = "tower")]
mod tower_support;
