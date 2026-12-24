use std::fmt;

/// 已验证的固定 UTC 偏移。
///
/// 正值表示东区，例如 `TimeZoneOffset::from_hours(8)` 为 `+08:00`。它不是 IANA
/// 时区，既不查询夏令时规则，也不执行时区转换。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimeZoneOffset(i32);

/// 构造 [`TimeZoneOffset`] 时发生的范围错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeZoneOffsetError {
    /// 整小时偏移不在 `-23..=23` 内。
    HoursOutOfRange {
        /// 调用方传入的整小时偏移量，单位为小时；合法范围是 `-23..=23`。
        ///
        /// 该值只反映范围分类，不包含其他输入或敏感信息；匹配此错误时可读取它来
        /// 诊断调用方的小时参数。
        hours: i32,
    },
    /// 秒级偏移不在 `-86_399..=86_399` 内。
    SecondsOutOfRange {
        /// 调用方传入的秒级偏移量，单位为秒；合法范围是 `-86_399..=86_399`。
        ///
        /// 该值是稳定的数值诊断信息，不是时区名称或其他敏感数据；匹配此错误时可用它
        /// 判断是否应改用合法的固定偏移。
        seconds: i32,
    },
}

impl TimeZoneOffset {
    /// UTC（零偏移）。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::time::TimeZoneOffset;
    ///
    /// assert_eq!(TimeZoneOffset::UTC.as_seconds(), 0);
    /// ```
    pub const UTC: Self = Self(0);

    /// 默认固定偏移（`+08:00`）。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::time::TimeZoneOffset;
    ///
    /// assert_eq!(TimeZoneOffset::DEFAULT.as_seconds(), 28_800);
    /// ```
    pub const DEFAULT: Self = Self(8 * 3_600);

    /// 从整小时构造固定偏移。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::time::TimeZoneOffset;
    ///
    /// assert_eq!(TimeZoneOffset::from_hours(8).unwrap().as_seconds(), 28_800);
    /// ```
    pub fn from_hours(hours: i32) -> Result<Self, TimeZoneOffsetError> {
        if !(-23..=23).contains(&hours) {
            return Err(TimeZoneOffsetError::HoursOutOfRange { hours });
        }
        // `-23..=23` 小时换算为 `-82_800..=82_800` 秒，静态落在合法秒级范围内。
        Ok(Self(hours * 3_600))
    }

    /// 从秒数构造固定偏移。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::time::TimeZoneOffset;
    ///
    /// assert_eq!(TimeZoneOffset::from_seconds(-19_815).unwrap().as_seconds(), -19_815);
    /// ```
    pub fn from_seconds(seconds: i32) -> Result<Self, TimeZoneOffsetError> {
        if !(-86_399..=86_399).contains(&seconds) {
            return Err(TimeZoneOffsetError::SecondsOutOfRange { seconds });
        }
        Ok(Self(seconds))
    }

    /// 返回与 UTC 相差的秒数。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::time::TimeZoneOffset;
    ///
    /// assert_eq!(TimeZoneOffset::UTC.as_seconds(), 0);
    /// ```
    pub const fn as_seconds(self) -> i32 {
        self.0
    }
}

impl Default for TimeZoneOffset {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl fmt::Display for TimeZoneOffsetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HoursOutOfRange { .. } => {
                formatter.write_str("fixed UTC offset hours are out of range")
            }
            Self::SecondsOutOfRange { .. } => {
                formatter.write_str("fixed UTC offset seconds are out of range")
            }
        }
    }
}

impl std::error::Error for TimeZoneOffsetError {}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{TimeZoneOffset, TimeZoneOffsetError};

    #[test]
    fn constructs_valid_offsets_and_constants() {
        assert_eq!(TimeZoneOffset::UTC.as_seconds(), 0);
        assert_eq!(TimeZoneOffset::DEFAULT.as_seconds(), 28_800);
        assert_eq!(TimeZoneOffset::default(), TimeZoneOffset::DEFAULT);
        assert_eq!(TimeZoneOffset::from_hours(0).unwrap(), TimeZoneOffset::UTC);
        assert_eq!(
            TimeZoneOffset::from_hours(-23).unwrap().as_seconds(),
            -82_800
        );
        assert_eq!(TimeZoneOffset::from_hours(23).unwrap().as_seconds(), 82_800);
        assert_eq!(
            TimeZoneOffset::from_seconds(-86_399).unwrap().as_seconds(),
            -86_399
        );
        assert_eq!(
            TimeZoneOffset::from_seconds(86_399).unwrap().as_seconds(),
            86_399
        );

        let mut set = HashSet::new();
        set.insert(TimeZoneOffset::from_hours(8).unwrap());
        assert!(set.contains(&TimeZoneOffset::DEFAULT));
    }

    #[test]
    fn rejects_out_of_range_offsets_with_stable_display() {
        for hours in [-24, i32::MIN, 24, i32::MAX] {
            let err = TimeZoneOffset::from_hours(hours).unwrap_err();
            assert_eq!(err, TimeZoneOffsetError::HoursOutOfRange { hours });
            assert_eq!(err.to_string(), "fixed UTC offset hours are out of range");
        }
        for seconds in [-86_400, i32::MIN, 86_400, i32::MAX] {
            let err = TimeZoneOffset::from_seconds(seconds).unwrap_err();
            assert_eq!(err, TimeZoneOffsetError::SecondsOutOfRange { seconds });
            assert_eq!(err.to_string(), "fixed UTC offset seconds are out of range");
        }
    }
}
