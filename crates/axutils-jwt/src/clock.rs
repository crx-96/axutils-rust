//! JWT 标准时间声明校验所使用的可注入时钟抽象。
//!
//! 默认使用 [`SystemClock`] 读取系统 Unix 纪元秒数；测试或特殊业务场景可实现 [`Clock`]
//! 并通过 [`crate::JwtCodec::with_clock`] 或 [`crate::JwtCodec::decode_with_clock`] 注入，
//! 也可直接调用 [`crate::JwtCodec::decode_at`] 传入确定性时间戳。

use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::JwtError;

/// 为 JWT `exp` / `nbf` / `iat` 时间校验提供当前 Unix 秒级时间戳的时钟特征。
///
/// 实现必须满足线程安全（`Send + Sync`），以便在支持 [`Clone`] 的 [`crate::JwtCodec`] 中
/// 跨线程共享。
///
/// # Examples
///
/// ```
/// use axutils_jwt::{Clock, JwtError};
///
/// struct FixedClock(u64);
///
/// impl Clock for FixedClock {
///     fn now_seconds(&self) -> Result<u64, JwtError> {
///         Ok(self.0)
///     }
/// }
///
/// assert_eq!(FixedClock(1_700_000_000).now_seconds().unwrap(), 1_700_000_000);
/// ```
pub trait Clock: Send + Sync {
    /// 返回当前时刻距离 Unix 纪元（`1970-01-01T00:00:00Z`）的整秒数。
    ///
    /// # Errors
    ///
    /// 当底层时钟不可用或系统时间早于 Unix 纪元时，返回 [`JwtError::InvalidClaim`]
    /// （`claim: "clock"`）。
    fn now_seconds(&self) -> Result<u64, JwtError>;
}

/// 基于 [`SystemTime::now`] 的默认系统时钟实现。
///
/// 零大小类型，无内部状态，每次调用实时读取操作系统墙钟时间。
///
/// # Examples
///
/// ```
/// use axutils_jwt::{Clock, SystemClock};
///
/// let now = SystemClock.now_seconds().unwrap();
/// assert!(now > 0);
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SystemClock;

impl Clock for SystemClock {
    /// 读取系统墙钟并转换为 Unix 纪元以来的整秒数；早于 Unix 纪元时返回时钟声明错误。
    fn now_seconds(&self) -> Result<u64, JwtError> {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .map_err(|_| JwtError::InvalidClaim { claim: "clock" })
    }
}
