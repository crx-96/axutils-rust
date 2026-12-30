//! `axutils-time` 领域错误类型与统一脱敏元数据实现。

use std::{error::Error, fmt};

use axutils_core::error::{ErrorCategory, ErrorMeta};

/// 统一日期时间模板中的 token 类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimeFormatToken {
    /// `yyyy`：带符号且绝对值至少为四位的公历年。
    Year,
    /// `MM`：两位月（`01..=12`）。
    Month,
    /// `dd`：两位日（`01..=31`）。
    Day,
    /// `HH`：两位小时（`00..=23`）。
    Hour,
    /// `mm`：两位分钟（`00..=59`）。
    Minute,
    /// `ss`：两位秒（`00..=59`）。
    Second,
    /// `SSS`：截断后的三位毫秒（`000..=999`）。
    Millisecond,
    /// `XXX`：`Z` 或固定 UTC 偏移（`±HH:MM` / `±HH:MM:SS`）。
    Offset,
    /// 未被统一模板语法支持的 ASCII 字母序列。
    UnknownAscii,
}

/// 参与格式化的时间值类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimeValueKind {
    /// 仅包含年、月、日的日期值。
    Date,
    /// 不含 UTC 偏移的日期时间值。
    DateTime,
    /// 附加固定 UTC 偏移的日期时间值。
    DateTimeWithOffset,
}

/// 时间戳获取、固定偏移校验与模板编译/渲染阶段的统一领域错误。
///
/// 所有变体的 [`fmt::Display`] 均输出稳定脱敏文本，不回显模板原文、日期值或环境信息；
/// [`Error::source`] 恒返回 `None`，避免透传底层第三方错误对象。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TimeError {
    /// 系统时钟早于 Unix 纪元（`1970-01-01 00:00:00 UTC`）。
    BeforeUnixEpoch,
    /// 整小时固定偏移超出合法范围 `-23..=23`。
    OffsetHoursOutOfRange {
        /// 调用方传入的整小时偏移量，单位为小时；合法范围是 `-23..=23`。
        hours: i32,
    },
    /// 秒级固定偏移超出合法范围 `-86_399..=86_399`。
    OffsetSecondsOutOfRange {
        /// 调用方传入的秒级偏移量，单位为秒；合法范围是 `-86_399..=86_399`。
        seconds: i32,
    },
    /// 模板中的单引号字面量缺少对应的结束引号。
    UnclosedLiteral {
        /// 未闭合单引号在模板字符串中的起始字节偏移。
        position: usize,
    },
    /// 模板包含统一语法未定义的 ASCII 字母 token。
    UnsupportedToken {
        /// 无效 token 在模板字符串中的起始字节偏移。
        position: usize,
        /// 识别出的 token 类别（当前为 [`TimeFormatToken::UnknownAscii`]）。
        token: TimeFormatToken,
    },
    /// 模板 token 不适用于当前时间值的类别。
    TokenNotSupportedForValue {
        /// 不适用 token 在模板字符串中的起始字节偏移。
        position: usize,
        /// 不适用的 token 类别。
        token: TimeFormatToken,
        /// 当前格式化值的类别。
        value_kind: TimeValueKind,
    },
    /// Chrono 的闰秒内部表示（`nanosecond >= 1_000_000_000`）不受统一模板支持。
    UnsupportedLeapSecond,
    /// Unix 时间戳加偏移换算后超出公历受支持年份范围（`0000..=9999`）或整数溢出。
    TimestampOutOfRange,
    /// 输入字符串不符合严格的 RFC 3339 日期时间格式或包含非法公历日期/偏移。
    InvalidRfc3339,
}

impl fmt::Display for TimeError {
    /// 输出稳定且不含输入原文或敏感信息的错误描述。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BeforeUnixEpoch => formatter.write_str("system time is before the Unix epoch"),
            Self::OffsetHoursOutOfRange { .. } => {
                formatter.write_str("fixed UTC offset hours are out of range")
            }
            Self::OffsetSecondsOutOfRange { .. } => {
                formatter.write_str("fixed UTC offset seconds are out of range")
            }
            Self::UnclosedLiteral { .. } => {
                formatter.write_str("date template contains an unclosed literal")
            }
            Self::UnsupportedToken { .. } => {
                formatter.write_str("date template contains an unsupported token")
            }
            Self::TokenNotSupportedForValue { .. } => {
                formatter.write_str("date template token is unsupported for this value kind")
            }
            Self::UnsupportedLeapSecond => {
                formatter.write_str("Chrono leap-second values are unsupported")
            }
            Self::TimestampOutOfRange => {
                formatter.write_str("Unix timestamp is out of supported range")
            }
            Self::InvalidRfc3339 => formatter.write_str("invalid RFC 3339 date-time string"),
        }
    }
}

impl Error for TimeError {}

impl ErrorMeta for TimeError {
    /// 返回脱敏后的高层错误分类。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::BeforeUnixEpoch => ErrorCategory::Internal,
            Self::OffsetHoursOutOfRange { .. }
            | Self::OffsetSecondsOutOfRange { .. }
            | Self::UnclosedLiteral { .. }
            | Self::UnsupportedToken { .. }
            | Self::TokenNotSupportedForValue { .. }
            | Self::UnsupportedLeapSecond
            | Self::TimestampOutOfRange
            | Self::InvalidRfc3339 => ErrorCategory::InvalidInput,
        }
    }

    /// 返回用于日志与告警的稳定错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::BeforeUnixEpoch => "time_before_unix_epoch",
            Self::OffsetHoursOutOfRange { .. } => "time_offset_hours_out_of_range",
            Self::OffsetSecondsOutOfRange { .. } => "time_offset_seconds_out_of_range",
            Self::UnclosedLiteral { .. } => "time_unclosed_literal",
            Self::UnsupportedToken { .. } => "time_unsupported_token",
            Self::TokenNotSupportedForValue { .. } => "time_token_not_supported",
            Self::UnsupportedLeapSecond => "time_unsupported_leap_second",
            Self::TimestampOutOfRange => "time_timestamp_out_of_range",
            Self::InvalidRfc3339 => "time_invalid_rfc3339",
        }
    }
}
