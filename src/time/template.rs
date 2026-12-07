use std::fmt;
#[cfg(any(feature = "chrono", feature = "time", feature = "jiff", test))]
use std::fmt::Write as _;

#[cfg(any(feature = "chrono", feature = "time", feature = "jiff", test))]
use super::TimeZoneOffset;

#[cfg(any(feature = "chrono", feature = "time", feature = "jiff"))]
pub(crate) const DATE_TEMPLATE: &str = "yyyy-MM-dd";
#[cfg(any(feature = "chrono", feature = "time", feature = "jiff"))]
pub(crate) const DATETIME_TEMPLATE: &str = "yyyy-MM-dd HH:mm:ss";

/// 统一日期模板中的 token 类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeFormatToken {
    /// `yyyy`：带符号且绝对值至少为四位的公历年。
    Year,
    /// `MM`：两位月。
    Month,
    /// `dd`：两位日。
    Day,
    /// `HH`：两位小时。
    Hour,
    /// `mm`：两位分钟。
    Minute,
    /// `ss`：两位秒。
    Second,
    /// `SSS`：截断后的三位毫秒。
    Millisecond,
    /// `XXX`：`Z` 或固定 UTC 偏移。
    Offset,
    /// 未被统一模板支持的 ASCII 字母序列。
    UnknownAscii,
}

/// 日期值的类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeValueKind {
    /// 仅包含年、月、日的日期。
    Date,
    /// 不含 UTC 偏移的日期时间。
    DateTime,
    /// 附加固定 UTC 偏移的日期时间。
    DateTimeWithOffset,
}

/// 统一日期模板的校验或渲染错误。
///
/// 错误只记录模板中的字节位置与紧凑 token 类别，不会回显模板或日期值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeFormatError {
    /// 单引号字面量没有对应的结束引号。
    UnclosedLiteral {
        /// 未闭合单引号在模板中的字节位置。
        position: usize,
    },
    /// 模板包含统一语法未定义的 token。
    UnsupportedToken {
        /// 无效 token 在模板中的字节位置。
        position: usize,
        /// 识别出的 token 类别。
        token: TimeFormatToken,
    },
    /// 模板 token 不适用于当前日期值类别。
    TokenNotSupportedForValue {
        /// 不适用 token 在模板中的字节位置。
        position: usize,
        /// 不适用的 token 类别。
        token: TimeFormatToken,
        /// 当前格式化值的类别。
        value_kind: TimeValueKind,
    },
    /// Chrono 的闰秒内部表示不受统一模板支持。
    UnsupportedLeapSecond,
}

impl fmt::Display for TimeFormatError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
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
        }
    }
}

impl std::error::Error for TimeFormatError {}

/// 统一日期模板渲染所需的公历年月日字段。
#[cfg(any(feature = "chrono", feature = "time", feature = "jiff", test))]
#[derive(Clone, Copy)]
pub(crate) struct DateFields {
    /// 公历年份，允许负年。
    pub(crate) year: i32,
    /// 公历月份，取值范围 `1..=12`。
    pub(crate) month: u8,
    /// 公历日期，取值范围 `1..=31`。
    pub(crate) day: u8,
}

/// 统一日期模板渲染所需的日内时分秒与纳秒字段。
#[cfg(any(feature = "chrono", feature = "time", feature = "jiff", test))]
#[derive(Clone, Copy)]
pub(crate) struct TimeFields {
    /// 小时，取值范围 `0..=23`。
    pub(crate) hour: u8,
    /// 分钟，取值范围 `0..=59`。
    pub(crate) minute: u8,
    /// 秒，取值范围 `0..=59`。
    pub(crate) second: u8,
    /// 秒内纳秒，取值范围 `0..=999_999_999`；渲染 `SSS` 时截断为毫秒。
    pub(crate) nanosecond: u32,
}

/// 按值类别收紧不变量的待渲染时间值，静态保证日期、时间与偏移字段存在性一致。
#[cfg(any(feature = "chrono", feature = "time", feature = "jiff", test))]
#[derive(Clone, Copy)]
pub(crate) enum RenderValue {
    /// 仅包含年月日的日期值。
    Date(DateFields),
    /// 不含 UTC 偏移的日期时间值。
    DateTime(DateFields, TimeFields),
    /// 附带固定 UTC 偏移的日期时间值。
    DateTimeWithOffset(DateFields, TimeFields, TimeZoneOffset),
}

#[cfg(any(feature = "chrono", feature = "time", feature = "jiff", test))]
impl RenderValue {
    /// 返回对外错误分类对应的日期值类别。
    const fn kind(self) -> TimeValueKind {
        match self {
            Self::Date(_) => TimeValueKind::Date,
            Self::DateTime(_, _) => TimeValueKind::DateTime,
            Self::DateTimeWithOffset(_, _, _) => TimeValueKind::DateTimeWithOffset,
        }
    }
}

/// 内部已识别的合法模板 token，排除只在报错时使用的 `UnknownAscii`。
#[cfg(any(feature = "chrono", feature = "time", feature = "jiff", test))]
#[derive(Clone, Copy)]
enum SupportedToken {
    /// `yyyy` 年份 token。
    Year,
    /// `MM` 月份 token。
    Month,
    /// `dd` 日期 token。
    Day,
    /// `HH` 小时 token。
    Hour,
    /// `mm` 分钟 token。
    Minute,
    /// `ss` 秒 token。
    Second,
    /// `SSS` 毫秒 token。
    Millisecond,
    /// `XXX` 固定 UTC 偏移 token。
    Offset,
}

#[cfg(any(feature = "chrono", feature = "time", feature = "jiff", test))]
impl SupportedToken {
    /// 转换为对外错误诊断使用的 [`TimeFormatToken`]。
    const fn into_public(self) -> TimeFormatToken {
        match self {
            Self::Year => TimeFormatToken::Year,
            Self::Month => TimeFormatToken::Month,
            Self::Day => TimeFormatToken::Day,
            Self::Hour => TimeFormatToken::Hour,
            Self::Minute => TimeFormatToken::Minute,
            Self::Second => TimeFormatToken::Second,
            Self::Millisecond => TimeFormatToken::Millisecond,
            Self::Offset => TimeFormatToken::Offset,
        }
    }
}

/// 按统一日期模板渲染时间值，遇到未闭合字面量、未知 token 或不匹配值类别时返回结构化错误。
#[cfg(any(feature = "chrono", feature = "time", feature = "jiff", test))]
pub(crate) fn render(template: &str, value: RenderValue) -> Result<String, TimeFormatError> {
    let mut output = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    let mut index = 0;
    let mut literal_start = None;
    while index < bytes.len() {
        if bytes[index] == b'\'' {
            if index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                output.push('\'');
                index += 2;
            } else if literal_start.is_some() {
                literal_start = None;
                index += 1;
            } else {
                literal_start = Some(index);
                index += 1;
            }
            continue;
        }
        if literal_start.is_none() && bytes[index].is_ascii_alphabetic() {
            let (token, length) =
                token_at(&bytes[index..]).ok_or(TimeFormatError::UnsupportedToken {
                    position: index,
                    token: TimeFormatToken::UnknownAscii,
                })?;
            render_token(&mut output, token, value, index)?;
            index += length;
            continue;
        }

        // 单引号和 ASCII 字母均为单字节 UTF-8，不会落在多字节字符中间，可整段切出复制。
        let start = index;
        index += 1;
        while index < bytes.len()
            && bytes[index] != b'\''
            && (literal_start.is_some() || !bytes[index].is_ascii_alphabetic())
        {
            index += 1;
        }
        output.push_str(&template[start..index]);
    }
    if let Some(position) = literal_start {
        return Err(TimeFormatError::UnclosedLiteral { position });
    }
    Ok(output)
}

/// 匹配输入前缀对应的合法模板 token 及其字节长度。
#[cfg(any(feature = "chrono", feature = "time", feature = "jiff", test))]
fn token_at(input: &[u8]) -> Option<(SupportedToken, usize)> {
    const TOKENS: [(&[u8], SupportedToken); 8] = [
        (b"yyyy", SupportedToken::Year),
        (b"SSS", SupportedToken::Millisecond),
        (b"XXX", SupportedToken::Offset),
        (b"MM", SupportedToken::Month),
        (b"dd", SupportedToken::Day),
        (b"HH", SupportedToken::Hour),
        (b"mm", SupportedToken::Minute),
        (b"ss", SupportedToken::Second),
    ];
    TOKENS
        .into_iter()
        .find_map(|(text, token)| input.starts_with(text).then_some((token, text.len())))
}

/// 校验 token 与值类别的兼容性并将对应字段写入输出缓冲区。
#[cfg(any(feature = "chrono", feature = "time", feature = "jiff", test))]
fn render_token(
    output: &mut String,
    token: SupportedToken,
    value: RenderValue,
    position: usize,
) -> Result<(), TimeFormatError> {
    let result = match (token, value) {
        (
            SupportedToken::Year,
            RenderValue::Date(date)
            | RenderValue::DateTime(date, _)
            | RenderValue::DateTimeWithOffset(date, _, _),
        ) => write_year(output, date.year),
        (
            SupportedToken::Month,
            RenderValue::Date(date)
            | RenderValue::DateTime(date, _)
            | RenderValue::DateTimeWithOffset(date, _, _),
        ) => write!(output, "{:02}", date.month),
        (
            SupportedToken::Day,
            RenderValue::Date(date)
            | RenderValue::DateTime(date, _)
            | RenderValue::DateTimeWithOffset(date, _, _),
        ) => write!(output, "{:02}", date.day),
        (
            SupportedToken::Hour,
            RenderValue::DateTime(_, time) | RenderValue::DateTimeWithOffset(_, time, _),
        ) => write!(output, "{:02}", time.hour),
        (
            SupportedToken::Minute,
            RenderValue::DateTime(_, time) | RenderValue::DateTimeWithOffset(_, time, _),
        ) => write!(output, "{:02}", time.minute),
        (
            SupportedToken::Second,
            RenderValue::DateTime(_, time) | RenderValue::DateTimeWithOffset(_, time, _),
        ) => write!(output, "{:02}", time.second),
        (
            SupportedToken::Millisecond,
            RenderValue::DateTime(_, time) | RenderValue::DateTimeWithOffset(_, time, _),
        ) => write!(output, "{:03}", time.nanosecond / 1_000_000),
        (SupportedToken::Offset, RenderValue::DateTimeWithOffset(_, _, offset)) => {
            write_offset(output, offset)
        }
        _ => {
            return Err(TimeFormatError::TokenNotSupportedForValue {
                position,
                token: token.into_public(),
                value_kind: value.kind(),
            });
        }
    };
    result.expect("writing to String cannot fail");
    Ok(())
}

/// 写入至少四位的带符号公历年份。
#[cfg(any(feature = "chrono", feature = "time", feature = "jiff", test))]
fn write_year(output: &mut String, year: i32) -> fmt::Result {
    if year < 0 {
        write!(output, "-{:04}", -(i64::from(year)))
    } else {
        write!(output, "{year:04}")
    }
}

/// 将固定 UTC 偏移格式化为 `Z` 或 `±HH:MM[:SS]`。
#[cfg(any(feature = "chrono", feature = "time", feature = "jiff", test))]
fn write_offset(output: &mut String, offset: TimeZoneOffset) -> fmt::Result {
    let seconds = offset.as_seconds();
    if seconds == 0 {
        return output.write_char('Z');
    }
    let sign = if seconds < 0 { '-' } else { '+' };
    let absolute = seconds.unsigned_abs();
    let hours = absolute / 3_600;
    let minutes = absolute % 3_600 / 60;
    let secs = absolute % 60;
    write!(output, "{sign}{hours:02}:{minutes:02}")?;
    if secs != 0 {
        write!(output, ":{secs:02}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::TimeZoneOffsetError;

    const DATE_FIELDS: DateFields = DateFields {
        year: -1,
        month: 2,
        day: 29,
    };

    const TIME_FIELDS: TimeFields = TimeFields {
        hour: 0,
        minute: 3,
        second: 4,
        nanosecond: 987_654_321,
    };

    #[test]
    fn renders_tokens_literals_and_offset_precision() {
        assert_eq!(
            render(
                "yyyy年MM月dd日 'at' HH:mm:ss.SSS XXX",
                RenderValue::DateTimeWithOffset(
                    DATE_FIELDS,
                    TIME_FIELDS,
                    TimeZoneOffset::from_seconds(19_815).unwrap()
                )
            )
            .unwrap(),
            "-0001年02月29日 at 00:03:04.987 +05:30:15"
        );
        assert_eq!(
            render(
                "XXX",
                RenderValue::DateTimeWithOffset(DATE_FIELDS, TIME_FIELDS, TimeZoneOffset::UTC)
            )
            .unwrap(),
            "Z"
        );
        assert_eq!(
            render(
                "yyyy-MM-dd HH:mm:ss",
                RenderValue::DateTime(DATE_FIELDS, TIME_FIELDS)
            )
            .unwrap(),
            "-0001-02-29 00:03:04"
        );
        assert_eq!(render("''", RenderValue::Date(DATE_FIELDS)).unwrap(), "'");
    }

    #[test]
    fn reports_template_errors_without_echoing_input() {
        assert_eq!(
            render("yyyy 'text", RenderValue::Date(DATE_FIELDS)),
            Err(TimeFormatError::UnclosedLiteral { position: 5 })
        );
        assert_eq!(
            render("yyyy-Q", RenderValue::Date(DATE_FIELDS)),
            Err(TimeFormatError::UnsupportedToken {
                position: 5,
                token: TimeFormatToken::UnknownAscii
            })
        );
        assert_eq!(
            render("HH", RenderValue::Date(DATE_FIELDS)),
            Err(TimeFormatError::TokenNotSupportedForValue {
                position: 0,
                token: TimeFormatToken::Hour,
                value_kind: TimeValueKind::Date
            })
        );
    }

    #[test]
    fn validates_offset_bounds_before_multiplication() {
        assert_eq!(TimeZoneOffset::default(), TimeZoneOffset::DEFAULT);
        assert_eq!(TimeZoneOffset::default().as_seconds(), 28_800);
        assert_eq!(TimeZoneOffset::from_hours(23).unwrap().as_seconds(), 82_800);
        assert_eq!(
            TimeZoneOffset::from_hours(-23).unwrap().as_seconds(),
            -82_800
        );
        assert_eq!(
            TimeZoneOffset::from_seconds(-86_399).unwrap().as_seconds(),
            -86_399
        );
        assert_eq!(
            TimeZoneOffset::from_seconds(86_399).unwrap().as_seconds(),
            86_399
        );
        assert_eq!(
            TimeZoneOffset::from_hours(-24),
            Err(TimeZoneOffsetError::HoursOutOfRange { hours: -24 })
        );
        assert_eq!(
            TimeZoneOffset::from_hours(24),
            Err(TimeZoneOffsetError::HoursOutOfRange { hours: 24 })
        );
        assert_eq!(
            TimeZoneOffset::from_seconds(-86_400),
            Err(TimeZoneOffsetError::SecondsOutOfRange { seconds: -86_400 })
        );
        assert_eq!(
            TimeZoneOffset::from_seconds(86_400),
            Err(TimeZoneOffsetError::SecondsOutOfRange { seconds: 86_400 })
        );
    }
}
