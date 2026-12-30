//! 已验证的固定 UTC 偏移量。

use std::fmt;

use crate::error::TimeError;

/// 已验证的固定 UTC 偏移。
///
/// 正值表示东区，例如 `TimeZoneOffset::from_hours(8)` 表示 `+08:00`。它不是 IANA 时区，
/// 既不查询夏令时规则，也不执行时区转换。内部秒级范围恒为 `-86_399..=86_399`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimeZoneOffset(i32);

impl TimeZoneOffset {
    /// UTC（零偏移）。
    pub const UTC: Self = Self(0);

    /// 默认固定偏移（`+08:00`，即 `28_800` 秒）。
    pub const DEFAULT: Self = Self(8 * 3_600);

    /// 从整小时偏移构造固定 UTC 偏移。
    ///
    /// 合法范围是 `-23..=23`；越界时返回 [`TimeError::OffsetHoursOutOfRange`]。
    pub const fn from_hours(hours: i32) -> Result<Self, TimeError> {
        if hours < -23 || hours > 23 {
            return Err(TimeError::OffsetHoursOutOfRange { hours });
        }
        // `-23..=23` 小时换算为 `-82_800..=82_800` 秒，静态不会溢出且落在合法秒级范围内。
        Ok(Self(hours * 3_600))
    }

    /// 从小时与分钟构造固定 UTC 偏移（适用于 `+05:30`、`-03:30`、`+05:45` 等非整点时区）。
    ///
    /// - `hours` 合法范围为 `-23..=23`，`minutes` 合法范围为 `-59..=59`；
    /// - 当 `hours` 与 `minutes` 均非零时，两者符号必须一致（如 `-03:30` 应写作 `from_hm(-3, -30)`），
    ///   防止符号歧义；
    /// - 越界或符号冲突时返回 [`TimeError::OffsetHoursOutOfRange`] 或
    ///   [`TimeError::OffsetSecondsOutOfRange`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_time::TimeZoneOffset;
    ///
    /// let ist = TimeZoneOffset::from_hm(5, 30).unwrap();
    /// assert_eq!(ist.to_string(), "+05:30");
    /// let nst = TimeZoneOffset::from_hm(-3, -30).unwrap();
    /// assert_eq!(nst.to_string(), "-03:30");
    /// assert!(TimeZoneOffset::from_hm(-3, 30).is_err());
    /// ```
    pub const fn from_hm(hours: i8, minutes: i8) -> Result<Self, TimeError> {
        let hours_i32 = hours as i32;
        if hours_i32 < -23 || hours_i32 > 23 {
            return Err(TimeError::OffsetHoursOutOfRange { hours: hours_i32 });
        }
        let minutes_i32 = minutes as i32;
        if minutes_i32 < -59
            || minutes_i32 > 59
            || (hours_i32 > 0 && minutes_i32 < 0)
            || (hours_i32 < 0 && minutes_i32 > 0)
        {
            return Err(TimeError::OffsetSecondsOutOfRange {
                seconds: hours_i32 * 3_600 + minutes_i32 * 60,
            });
        }
        Self::from_seconds(hours_i32 * 3_600 + minutes_i32 * 60)
    }

    /// 从秒级偏移构造固定 UTC 偏移。
    ///
    /// 合法范围是 `-86_399..=86_399`；越界时返回 [`TimeError::OffsetSecondsOutOfRange`]。
    pub const fn from_seconds(seconds: i32) -> Result<Self, TimeError> {
        if seconds < -86_399 || seconds > 86_399 {
            return Err(TimeError::OffsetSecondsOutOfRange { seconds });
        }
        Ok(Self(seconds))
    }

    /// 返回与 UTC 相差的秒数（东区为正，西区为负）。
    pub const fn as_seconds(self) -> i32 {
        self.0
    }

    /// 将当前偏移按 `Z` 或 `±HH:MM[:SS]` 格式追加写入字符串缓冲区。
    pub(crate) fn write_iso8601(self, output: &mut String) {
        let seconds = self.0;
        if seconds == 0 {
            output.push('Z');
            return;
        }
        output.push(if seconds < 0 { '-' } else { '+' });
        let absolute = seconds.unsigned_abs();
        let hours = (absolute / 3_600) as u8;
        let minutes = ((absolute % 3_600) / 60) as u8;
        let secs = (absolute % 60) as u8;
        push_2digits(output, hours);
        output.push(':');
        push_2digits(output, minutes);
        if secs != 0 {
            output.push(':');
            push_2digits(output, secs);
        }
    }
}

impl Default for TimeZoneOffset {
    /// 返回默认固定偏移 [`TimeZoneOffset::DEFAULT`]（`+08:00`）。
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl fmt::Display for TimeZoneOffset {
    /// 以 `Z` 或 `±HH:MM[:SS]` 格式输出固定 UTC 偏移。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 最长输出形如 "+23:59:59"，共 9 字节。
        let mut buffer = String::with_capacity(9);
        self.write_iso8601(&mut buffer);
        formatter.write_str(&buffer)
    }
}

/// 将两位无符号整数按十进制前导补零写入输出缓冲区。
#[inline]
pub(crate) fn push_2digits(output: &mut String, value: u8) {
    debug_assert!(value < 100);
    output.push((b'0' + value / 10) as char);
    output.push((b'0' + value % 10) as char);
}
