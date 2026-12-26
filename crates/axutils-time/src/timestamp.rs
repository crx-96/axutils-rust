//! 具名 Unix 时间戳快照结构。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::error::TimeError;

/// 同一时刻采样得到的 Unix 时间戳（自 `1970-01-01 00:00:00 UTC` 起经过的完整时间）。
///
/// 使用具名字段与访问器替代旧版四元组，避免调用方混淆秒、毫秒、微秒与纳秒的顺序。
/// 四个精度值均由同一次采样或同一个 [`Duration`] 推导，静态保证单位换算一致性。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnixTimestamp {
    /// 完整的 Unix 秒数。
    seconds: u64,
    /// 完整的 Unix 毫秒数。
    milliseconds: u128,
    /// 完整的 Unix 微秒数。
    microseconds: u128,
    /// 完整的 Unix 纳秒数。
    nanoseconds: u128,
}

impl UnixTimestamp {
    /// Unix 纪元零点（`1970-01-01 00:00:00 UTC`）。
    pub const EPOCH: Self = Self::from_duration(Duration::ZERO);

    /// 读取当前系统时间并构造时间戳快照。
    ///
    /// 若系统时钟早于 Unix 纪元，返回 [`TimeError::BeforeUnixEpoch`] 而非 panic。
    pub fn now() -> Result<Self, TimeError> {
        Self::from_system_time(SystemTime::now())
    }

    /// 获取当前 Unix 时间戳的完整秒数。
    ///
    /// 若系统时钟早于 Unix 纪元，返回 [`TimeError::BeforeUnixEpoch`]。
    pub fn now_seconds() -> Result<u64, TimeError> {
        Ok(Self::now()?.seconds)
    }

    /// 获取当前 Unix 时间戳的完整毫秒数。
    ///
    /// 若系统时钟早于 Unix 纪元，返回 [`TimeError::BeforeUnixEpoch`]。
    pub fn now_milliseconds() -> Result<u128, TimeError> {
        Ok(Self::now()?.milliseconds)
    }

    /// 获取当前 Unix 时间戳的完整微秒数。
    ///
    /// 若系统时钟早于 Unix 纪元，返回 [`TimeError::BeforeUnixEpoch`]。
    pub fn now_microseconds() -> Result<u128, TimeError> {
        Ok(Self::now()?.microseconds)
    }

    /// 获取当前 Unix 时间戳的完整纳秒数。
    ///
    /// 若系统时钟早于 Unix 纪元，返回 [`TimeError::BeforeUnixEpoch`]。
    pub fn now_nanoseconds() -> Result<u128, TimeError> {
        Ok(Self::now()?.nanoseconds)
    }

    /// 从指定的 [`SystemTime`] 构造时间戳快照，便于测试注入纪元前后边界时间。
    ///
    /// 若 `time` 早于 [`UNIX_EPOCH`]，返回 [`TimeError::BeforeUnixEpoch`]。
    pub fn from_system_time(time: SystemTime) -> Result<Self, TimeError> {
        let duration = time
            .duration_since(UNIX_EPOCH)
            .map_err(|_| TimeError::BeforeUnixEpoch)?;
        Ok(Self::from_duration(duration))
    }

    /// 从自 Unix 纪元起经过的 [`Duration`] 零开销构造时间戳快照。
    pub const fn from_duration(duration: Duration) -> Self {
        Self {
            seconds: duration.as_secs(),
            milliseconds: duration.as_millis(),
            microseconds: duration.as_micros(),
            nanoseconds: duration.as_nanos(),
        }
    }

    /// 返回完整的 Unix 秒数。
    pub const fn seconds(self) -> u64 {
        self.seconds
    }

    /// 返回完整的 Unix 毫秒数。
    pub const fn milliseconds(self) -> u128 {
        self.milliseconds
    }

    /// 返回完整的 Unix 微秒数。
    pub const fn microseconds(self) -> u128 {
        self.microseconds
    }

    /// 返回完整的 Unix 纳秒数。
    pub const fn nanoseconds(self) -> u128 {
        self.nanoseconds
    }

    /// 还原自 Unix 纪元起经过的 [`Duration`]。
    pub const fn as_duration(self) -> Duration {
        // 纳秒字段始终由 `Duration` 计算而来，对 1e9 取模必然落在 `0..=999_999_999` 内。
        Duration::new(self.seconds, (self.nanoseconds % 1_000_000_000) as u32)
    }
}

impl From<Duration> for UnixTimestamp {
    fn from(duration: Duration) -> Self {
        Self::from_duration(duration)
    }
}

impl From<UnixTimestamp> for Duration {
    fn from(timestamp: UnixTimestamp) -> Self {
        timestamp.as_duration()
    }
}

impl TryFrom<SystemTime> for UnixTimestamp {
    type Error = TimeError;

    fn try_from(time: SystemTime) -> Result<Self, Self::Error> {
        Self::from_system_time(time)
    }
}
