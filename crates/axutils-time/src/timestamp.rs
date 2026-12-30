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

    /// 安全加上指定秒数并保留亚秒精度；秒数溢出 `u64::MAX` 时返回 `None`。
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use axutils_time::UnixTimestamp;
    ///
    /// let ts = UnixTimestamp::from_duration(Duration::new(100, 500_000_000));
    /// let later = ts.checked_add_seconds(60).unwrap();
    /// assert_eq!(later.seconds(), 160);
    /// assert_eq!(later.milliseconds(), 160_500);
    /// assert_eq!(ts.checked_add_seconds(u64::MAX), None);
    /// ```
    pub const fn checked_add_seconds(self, seconds: u64) -> Option<Self> {
        let Some(total_seconds) = self.seconds.checked_add(seconds) else {
            return None;
        };
        let subsec_nanos = (self.nanoseconds % 1_000_000_000) as u32;
        Some(Self::from_duration(Duration::new(
            total_seconds,
            subsec_nanos,
        )))
    }

    /// 安全减去指定秒数并保留亚秒精度；结果早于 Unix 纪元时返回 `None`。
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use axutils_time::UnixTimestamp;
    ///
    /// let ts = UnixTimestamp::from_duration(Duration::new(100, 250_000_000));
    /// let earlier = ts.checked_sub_seconds(40).unwrap();
    /// assert_eq!(earlier.seconds(), 60);
    /// assert_eq!(earlier.milliseconds(), 60_250);
    /// assert_eq!(ts.checked_sub_seconds(101), None);
    /// ```
    pub const fn checked_sub_seconds(self, seconds: u64) -> Option<Self> {
        let Some(total_seconds) = self.seconds.checked_sub(seconds) else {
            return None;
        };
        let subsec_nanos = (self.nanoseconds % 1_000_000_000) as u32;
        Some(Self::from_duration(Duration::new(
            total_seconds,
            subsec_nanos,
        )))
    }

    /// 计算当前时间戳相对更早时间戳 `earlier` 经过的时长；若 `self < earlier` 返回 `None`。
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use axutils_time::UnixTimestamp;
    ///
    /// let start = UnixTimestamp::from_duration(Duration::from_millis(1_200));
    /// let end = UnixTimestamp::from_duration(Duration::from_millis(3_700));
    /// assert_eq!(end.elapsed_since(start), Some(Duration::from_millis(2_500)));
    /// assert_eq!(start.elapsed_since(end), None);
    /// ```
    pub const fn elapsed_since(self, earlier: Self) -> Option<Duration> {
        self.as_duration().checked_sub(earlier.as_duration())
    }

    /// 以 `u64` 毫秒数返回当前时间戳；若超出 `u64::MAX` 则返回 `None`。
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use axutils_time::UnixTimestamp;
    ///
    /// let ts = UnixTimestamp::from_duration(Duration::from_millis(12_345));
    /// assert_eq!(ts.milliseconds_u64(), Some(12_345));
    /// assert_eq!(UnixTimestamp::from_duration(Duration::MAX).milliseconds_u64(), None);
    /// ```
    pub const fn milliseconds_u64(self) -> Option<u64> {
        if self.milliseconds <= u64::MAX as u128 {
            Some(self.milliseconds as u64)
        } else {
            None
        }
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
