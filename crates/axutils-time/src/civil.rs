//! 零第三方依赖的固定偏移 Unix 时间戳格式化与公历 ISO 日期校验。
//!
//! 基于纯 `i128` 整数运算与 Howard Hinnant `civil_from_days` 公历算法实现，
//! 对纪元前负时间戳严格采用欧几里得除法（向负无穷取整），全链路绝不 panic。

use crate::{
    error::TimeError,
    offset::TimeZoneOffset,
    template::{DateFields, DateTimeTemplate, RenderValue, TimeFields},
};

/// 一天的标准秒数（不考虑闰秒）。
const SECONDS_PER_DAY: i128 = 86_400;

/// 支持的最小公历年份。
const MIN_YEAR: i128 = 0;

/// 支持的最大公历年份。
const MAX_YEAR: i128 = 9_999;

/// 将 Unix 秒时间戳按固定 [`TimeZoneOffset`] 偏移后，使用预编译模板格式化。
///
/// 仅执行固定偏移换算，不涉及 IANA 时区数据库或夏令时规则；年份超出 `0000..=9999`
/// 时返回 [`TimeError::TimestampOutOfRange`]。
///
/// # Errors
///
/// 当时间戳换算后年份越界或模板与当前值不兼容时返回 [`TimeError`]。
///
/// # Examples
///
/// ```
/// use axutils_time::{DateTimeTemplate, TimeZoneOffset, format_unix_seconds};
///
/// assert_eq!(
///     format_unix_seconds(0, TimeZoneOffset::UTC, &DateTimeTemplate::ISO_DATETIME).unwrap(),
///     "1970-01-01 00:00:00"
/// );
/// assert_eq!(
///     format_unix_seconds(0, TimeZoneOffset::DEFAULT, &DateTimeTemplate::RFC3339_SECONDS).unwrap(),
///     "1970-01-01T08:00:00+08:00"
/// );
/// ```
pub fn format_unix_seconds(
    unix_seconds: i64,
    offset: TimeZoneOffset,
    template: &DateTimeTemplate,
) -> Result<String, TimeError> {
    format_unix_parts(i128::from(unix_seconds), 0, offset, template)
}

/// 将 Unix 毫秒时间戳按固定 [`TimeZoneOffset`] 偏移后，使用预编译模板格式化。
///
/// 纪元前负时间戳采用欧几里得除法向负无穷取整（例如 `-1` 毫秒对应
/// `1969-12-31 23:59:59.999 UTC`）。
///
/// # Errors
///
/// 当时间戳换算后年份越界或模板与当前值不兼容时返回 [`TimeError`]。
pub fn format_unix_millis(
    unix_millis: i64,
    offset: TimeZoneOffset,
    template: &DateTimeTemplate,
) -> Result<String, TimeError> {
    let millis = i128::from(unix_millis);
    let secs = millis.div_euclid(1_000);
    let sub_ms = millis.rem_euclid(1_000) as u32;
    format_unix_parts(secs, sub_ms * 1_000_000, offset, template)
}

/// 将 Unix 微秒时间戳按固定 [`TimeZoneOffset`] 偏移后，使用预编译模板格式化。
///
/// 纪元前负时间戳采用欧几里得除法向负无穷取整（例如 `-1` 微秒对应
/// `1969-12-31 23:59:59.999` 截断毫秒 UTC）。
///
/// # Errors
///
/// 当时间戳换算后年份越界或模板与当前值不兼容时返回 [`TimeError`]。
pub fn format_unix_micros(
    unix_micros: i64,
    offset: TimeZoneOffset,
    template: &DateTimeTemplate,
) -> Result<String, TimeError> {
    let micros = i128::from(unix_micros);
    let secs = micros.div_euclid(1_000_000);
    let sub_us = micros.rem_euclid(1_000_000) as u32;
    format_unix_parts(secs, sub_us * 1_000, offset, template)
}

/// 严格校验公历 `YYYY-MM-DD` 日期字符串（10 字节 ASCII，年份 `0001..=9999`，含闰年规则）。
///
/// 拒绝任何前导/尾随空白、非 ASCII 数字、年份 `0000` 以及不存在的公历日期（如 `2023-02-29`、
/// `1900-02-29`）。
///
/// # Examples
///
/// ```
/// use axutils_time::is_valid_iso_date;
///
/// assert!(is_valid_iso_date("2024-02-29"));
/// assert!(is_valid_iso_date("2000-02-29"));
/// assert!(!is_valid_iso_date("1900-02-29"));
/// assert!(!is_valid_iso_date("2023-02-29"));
/// assert!(!is_valid_iso_date("0000-01-01"));
/// assert!(!is_valid_iso_date(" 2024-01-01"));
/// ```
#[must_use]
pub fn is_valid_iso_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let Some(year) = parse_ascii_digits(&bytes[0..4]) else {
        return false;
    };
    let Some(month) = parse_ascii_digits(&bytes[5..7]) else {
        return false;
    };
    let Some(day) = parse_ascii_digits(&bytes[8..10]) else {
        return false;
    };
    if year == 0 || !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    day <= days_in_month(year, month)
}

/// 零第三方依赖严格解析 RFC 3339 日期时间字符串为 Unix 秒时间戳（舍弃 `[0, 1)` 秒内非负亚秒
/// 偏移，对纪元前负时间戳即向负无穷向下取整 `floor`，与 [`format_unix_seconds`] 欧几里得语义一致）。
///
/// 接受格式 `YYYY-MM-DD(T|t)HH:MM:SS(.f{1,9})?(Z|z|±HH:MM)`，拒绝前后空白、非公历合法日期、
/// 闰秒（`60`）以及缺失时区偏移的本地时间字符串。
///
/// # Errors
///
/// 输入不符合 RFC 3339 格式或公历日期非法时返回 [`TimeError::InvalidRfc3339`]。
///
/// # Examples
///
/// ```
/// use axutils_time::parse_rfc3339_unix_seconds;
///
/// assert_eq!(parse_rfc3339_unix_seconds("1970-01-01T00:00:00Z").unwrap(), 0);
/// assert_eq!(parse_rfc3339_unix_seconds("1970-01-01T08:00:00+08:00").unwrap(), 0);
/// assert_eq!(parse_rfc3339_unix_seconds("1969-12-31T23:59:59Z").unwrap(), -1);
/// assert!(parse_rfc3339_unix_seconds("2023-02-29T00:00:00Z").is_err());
/// ```
pub fn parse_rfc3339_unix_seconds(input: &str) -> Result<i64, TimeError> {
    let (secs, _sub_millis) = parse_rfc3339_parts(input)?;
    i64::try_from(secs).map_err(|_| TimeError::TimestampOutOfRange)
}

/// 零第三方依赖严格解析 RFC 3339 日期时间字符串为 Unix 毫秒时间戳。
///
/// 若包含小数秒（1–9 位数字），取前 3 位毫秒精度并舍弃更细微秒/纳秒位；与
/// [`format_unix_millis`] 在纪元前后（含负时间戳）均可精确往返。
///
/// # Errors
///
/// 输入不符合 RFC 3339 格式或公历日期非法时返回 [`TimeError::InvalidRfc3339`]；
/// 换算为 `i64` 毫秒溢出时返回 [`TimeError::TimestampOutOfRange`]。
///
/// # Examples
///
/// ```
/// use axutils_time::parse_rfc3339_unix_millis;
///
/// assert_eq!(parse_rfc3339_unix_millis("1970-01-01T00:00:00.25Z").unwrap(), 250);
/// assert_eq!(parse_rfc3339_unix_millis("1969-12-31T23:59:59.999Z").unwrap(), -1);
/// ```
pub fn parse_rfc3339_unix_millis(input: &str) -> Result<i64, TimeError> {
    let (secs, sub_millis) = parse_rfc3339_parts(input)?;
    let millis = secs
        .checked_mul(1_000)
        .and_then(|base| base.checked_add(i128::from(sub_millis)))
        .ok_or(TimeError::TimestampOutOfRange)?;
    i64::try_from(millis).map_err(|_| TimeError::TimestampOutOfRange)
}

/// 解析 RFC 3339 字节流并返回 `(unix_seconds, subsec_millis)`；`subsec_millis` 恒在 `0..1000`。
fn parse_rfc3339_parts(input: &str) -> Result<(i128, u32), TimeError> {
    let bytes = input.as_bytes();
    // 最小合法 RFC 3339 串形如 "1970-01-01T00:00:00Z"（20 字节）。
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(TimeError::InvalidRfc3339);
    }

    let year = parse_ascii_digits(&bytes[0..4]).ok_or(TimeError::InvalidRfc3339)?;
    let month = parse_ascii_digits(&bytes[5..7]).ok_or(TimeError::InvalidRfc3339)?;
    let day = parse_ascii_digits(&bytes[8..10]).ok_or(TimeError::InvalidRfc3339)?;
    let hour = parse_ascii_digits(&bytes[11..13]).ok_or(TimeError::InvalidRfc3339)?;
    let minute = parse_ascii_digits(&bytes[14..16]).ok_or(TimeError::InvalidRfc3339)?;
    let second = parse_ascii_digits(&bytes[17..19]).ok_or(TimeError::InvalidRfc3339)?;

    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return Err(TimeError::InvalidRfc3339);
    }

    let mut pos = 19;
    let mut sub_millis = 0u32;
    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
        let frac_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            let idx = pos - frac_start;
            if idx >= 9 {
                return Err(TimeError::InvalidRfc3339);
            }
            if idx < 3 {
                let weight = match idx {
                    0 => 100,
                    1 => 10,
                    _ => 1,
                };
                sub_millis += u32::from(bytes[pos] - b'0') * weight;
            }
            pos += 1;
        }
        if pos == frac_start {
            return Err(TimeError::InvalidRfc3339);
        }
    }

    let tz = &bytes[pos..];
    let offset_seconds: i128 = match tz {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let off_h = parse_ascii_digits(&[*h1, *h2]).ok_or(TimeError::InvalidRfc3339)?;
            let off_m = parse_ascii_digits(&[*m1, *m2]).ok_or(TimeError::InvalidRfc3339)?;
            if off_h > 23 || off_m > 59 {
                return Err(TimeError::InvalidRfc3339);
            }
            let total = i128::from(off_h) * 3_600 + i128::from(off_m) * 60;
            if *sign == b'-' { -total } else { total }
        }
        _ => return Err(TimeError::InvalidRfc3339),
    };

    let days = days_from_civil(year, month, day);
    let local_seconds = days * SECONDS_PER_DAY
        + i128::from(hour) * 3_600
        + i128::from(minute) * 60
        + i128::from(second);
    Ok((local_seconds - offset_seconds, sub_millis))
}

/// Howard Hinnant 纯整数 `days_from_civil` 算法：将公历 `(y, m, d)` 转为自 1970-01-01 起的天数。
const fn days_from_civil(year: u32, month: u32, day: u32) -> i128 {
    let y = (year as i128) - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = month as i128;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as i128) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 将拆解后的 Unix 秒与秒内纳秒偏移换算为公历日期时间并通过模板渲染。
fn format_unix_parts(
    unix_seconds: i128,
    subsec_nanos: u32,
    offset: TimeZoneOffset,
    template: &DateTimeTemplate,
) -> Result<String, TimeError> {
    let shifted = unix_seconds
        .checked_add(i128::from(offset.as_seconds()))
        .ok_or(TimeError::TimestampOutOfRange)?;
    let days = shifted.div_euclid(SECONDS_PER_DAY);
    let secs_of_day = shifted.rem_euclid(SECONDS_PER_DAY) as u32;

    let (year, month, day) = civil_from_days(days)?;
    let hour = (secs_of_day / 3_600) as u8;
    let minute = ((secs_of_day % 3_600) / 60) as u8;
    let second = (secs_of_day % 60) as u8;

    template.render(RenderValue::DateTimeWithOffset(
        DateFields { year, month, day },
        TimeFields {
            hour,
            minute,
            second,
            nanosecond: subsec_nanos,
        },
        offset,
    ))
}

/// Howard Hinnant 纯整数 `civil_from_days` 算法：将自 1970-01-01 起的天数转为公历 `(y, m, d)`。
///
/// 算法参考：<https://howardhinnant.github.io/date_algorithms.html#civil_from_days>。
/// 若换算后年份超出 `0000..=9999`，返回 [`TimeError::TimestampOutOfRange`]。
fn civil_from_days(days_since_epoch: i128) -> Result<(i32, u8, u8), TimeError> {
    let z = days_since_epoch
        .checked_add(719_468)
        .ok_or(TimeError::TimestampOutOfRange)?;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe
        .checked_add(era.checked_mul(400).ok_or(TimeError::TimestampOutOfRange)?)
        .ok_or(TimeError::TimestampOutOfRange)?;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i128::from(month <= 2);

    if !(MIN_YEAR..=MAX_YEAR).contains(&year) {
        return Err(TimeError::TimestampOutOfRange);
    }
    Ok((year as i32, month as u8, day as u8))
}

/// 将定长 ASCII 十进制数字切片解析为无符号整数。
fn parse_ascii_digits(bytes: &[u8]) -> Option<u32> {
    let mut value = 0u32;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(byte - b'0');
    }
    Some(value)
}

/// 返回指定公历年月的天数（遵循 4/100/400 闰年规则）。
const fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}
