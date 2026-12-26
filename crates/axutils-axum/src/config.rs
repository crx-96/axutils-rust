//! Axum 服务安全限额与优雅排空配置。
//!
//! 与 3.x 中仅声明不挂载的假配置不同，本包在 [`crate::AxumServerBuilder::build`] 阶段将
//! [`AxumConfig`] 中的所有已启用限额真实挂载为中间件 Layer，并在编译期隐藏未启用对应
//! feature 时的 setter，从类型系统上杜绝“配置了限额但静默失效”。

use std::time::Duration;

use crate::error::AxumError;
#[cfg(feature = "tower-http")]
use crate::middleware::TimeoutStatus;

/// 允许设置的最小超时或排空时长（1 毫秒）。
pub(crate) const MIN_DURATION: Duration = Duration::from_millis(1);
/// 允许设置的最大超时或排空时长（10 分钟）。
pub(crate) const MAX_DURATION: Duration = Duration::from_secs(600);
/// 允许设置的最大请求体字节上限（64 MiB）。
#[cfg(feature = "tower-http")]
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
/// 允许设置的最大全局并发请求数（65,536）。
#[cfg(feature = "tower")]
pub(crate) const MAX_CONCURRENCY: usize = 65_536;

/// Axum 服务的有界安全配置。
///
/// - `drain_timeout` 在任意 feature 下均可用，默认 30 秒，用于限制优雅停机时的连接排空等待上限；
/// - 启用 `tower-http` 后，提供 `service_timeout`、`timeout_status` 与 `max_body_bytes`，
///   并在构建服务时真实挂载为 `TimeoutLayer` 与 `RequestBodyLimitLayer`；
/// - 启用 `tower` 后，提供 `max_concurrency`，并在构建服务时真实挂载为全局并发限制与
///   fail-fast 503 过载保护 Layer。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AxumConfig {
    /// 收到关闭信号后等待存量连接排空的最长时长，默认 30 秒，范围 1 毫秒..=10 分钟。
    drain_timeout: Duration,
    /// 单次请求 service future 的超时预算，默认 30 秒，范围 1 毫秒..=10 分钟。
    #[cfg(feature = "tower-http")]
    service_timeout: Duration,
    /// 服务超时返回的 HTTP 状态码，默认 408 Request Timeout。
    #[cfg(feature = "tower-http")]
    timeout_status: TimeoutStatus,
    /// 单次请求允许的最大请求体字节数，默认 1 MiB，范围 1 字节..=64 MiB。
    #[cfg(feature = "tower-http")]
    max_body_bytes: usize,
    /// 全局并发处理请求上限，默认 1,024，范围 1..=65,536。
    #[cfg(feature = "tower")]
    max_concurrency: usize,
}

impl Default for AxumConfig {
    /// 使用有界安全默认值初始化配置。
    fn default() -> Self {
        Self {
            drain_timeout: Duration::from_secs(30),
            #[cfg(feature = "tower-http")]
            service_timeout: Duration::from_secs(30),
            #[cfg(feature = "tower-http")]
            timeout_status: TimeoutStatus::RequestTimeout,
            #[cfg(feature = "tower-http")]
            max_body_bytes: 1024 * 1024,
            #[cfg(feature = "tower")]
            max_concurrency: 1024,
        }
    }
}

impl AxumConfig {
    /// 创建带默认有界限额的配置实例。
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use axutils_axum::AxumConfig;
    ///
    /// assert_eq!(AxumConfig::new().drain_timeout(), Duration::from_secs(30));
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置优雅停机时的连接排空上限，范围 1 毫秒..=10 分钟。
    ///
    /// 超出该时长仍有慢连接未结束时，服务会强制断开残留连接并返回
    /// `ServeOutcome::drain_timed_out() == true`，避免进程无限卡死退出。
    ///
    /// # Errors
    ///
    /// 时长小于 1 毫秒或大于 10 分钟时返回 `AxumError::InvalidConfig { field: "drain_timeout" }`。
    pub fn with_drain_timeout(mut self, value: Duration) -> Result<Self, AxumError> {
        if !(MIN_DURATION..=MAX_DURATION).contains(&value) {
            return Err(AxumError::InvalidConfig {
                field: "drain_timeout",
            });
        }
        self.drain_timeout = value;
        Ok(self)
    }

    /// 返回优雅停机的连接排空时长上限。
    #[must_use]
    pub const fn drain_timeout(&self) -> Duration {
        self.drain_timeout
    }

    /// 设置 service future 超时预算，范围 1 毫秒..=10 分钟（需启用 `tower-http` feature）。
    ///
    /// 该配置会在 [`crate::AxumServerBuilder::build`] 时真实挂载为 `TimeoutLayer`。
    ///
    /// # Errors
    ///
    /// 时长越界时返回 `AxumError::InvalidConfig { field: "service_timeout" }`。
    #[cfg(feature = "tower-http")]
    #[cfg_attr(docsrs, doc(cfg(feature = "tower-http")))]
    pub fn with_service_timeout(mut self, value: Duration) -> Result<Self, AxumError> {
        if !(MIN_DURATION..=MAX_DURATION).contains(&value) {
            return Err(AxumError::InvalidConfig {
                field: "service_timeout",
            });
        }
        self.service_timeout = value;
        Ok(self)
    }

    /// 设置服务超时时返回的 HTTP 状态码（408 或 504，需启用 `tower-http` feature）。
    #[cfg(feature = "tower-http")]
    #[cfg_attr(docsrs, doc(cfg(feature = "tower-http")))]
    #[must_use]
    pub const fn with_timeout_status(mut self, status: TimeoutStatus) -> Self {
        self.timeout_status = status;
        self
    }

    /// 设置单次请求体最大字节数，范围 1 字节..=64 MiB（需启用 `tower-http` feature）。
    ///
    /// 该配置会在 [`crate::AxumServerBuilder::build`] 时真实挂载为 `RequestBodyLimitLayer`，
    /// 超限时返回 HTTP 413 Payload Too Large。
    ///
    /// # Errors
    ///
    /// 字节数为 `0` 或大于 64 MiB 时返回 `AxumError::InvalidConfig { field: "max_body_bytes" }`。
    #[cfg(feature = "tower-http")]
    #[cfg_attr(docsrs, doc(cfg(feature = "tower-http")))]
    pub fn with_max_body_bytes(mut self, value: usize) -> Result<Self, AxumError> {
        if !(1..=MAX_BODY_BYTES).contains(&value) {
            return Err(AxumError::InvalidConfig {
                field: "max_body_bytes",
            });
        }
        self.max_body_bytes = value;
        Ok(self)
    }

    /// 返回 service future 超时预算（需启用 `tower-http` feature）。
    #[cfg(feature = "tower-http")]
    #[cfg_attr(docsrs, doc(cfg(feature = "tower-http")))]
    #[must_use]
    pub const fn service_timeout(&self) -> Duration {
        self.service_timeout
    }

    /// 返回服务超时响应状态码配置（需启用 `tower-http` feature）。
    #[cfg(feature = "tower-http")]
    #[cfg_attr(docsrs, doc(cfg(feature = "tower-http")))]
    #[must_use]
    pub const fn timeout_status(&self) -> TimeoutStatus {
        self.timeout_status
    }

    /// 返回单次请求体最大字节上限（需启用 `tower-http` feature）。
    #[cfg(feature = "tower-http")]
    #[cfg_attr(docsrs, doc(cfg(feature = "tower-http")))]
    #[must_use]
    pub const fn max_body_bytes(&self) -> usize {
        self.max_body_bytes
    }

    /// 设置全局并发处理上限，范围 1..=65,536（需启用 `tower` feature）。
    ///
    /// 该配置会在 [`crate::AxumServerBuilder::build`] 时真实挂载为全局并发限制 +
    /// fail-fast 503 过载保护 Layer。
    ///
    /// # Errors
    ///
    /// 配额为 `0` 或大于 65,536 时返回 `AxumError::InvalidConfig { field: "max_concurrency" }`。
    #[cfg(feature = "tower")]
    #[cfg_attr(docsrs, doc(cfg(feature = "tower")))]
    pub fn with_max_concurrency(mut self, value: usize) -> Result<Self, AxumError> {
        if !(1..=MAX_CONCURRENCY).contains(&value) {
            return Err(AxumError::InvalidConfig {
                field: "max_concurrency",
            });
        }
        self.max_concurrency = value;
        Ok(self)
    }

    /// 返回全局并发处理上限（需启用 `tower` feature）。
    #[cfg(feature = "tower")]
    #[cfg_attr(docsrs, doc(cfg(feature = "tower")))]
    #[must_use]
    pub const fn max_concurrency(&self) -> usize {
        self.max_concurrency
    }
}
