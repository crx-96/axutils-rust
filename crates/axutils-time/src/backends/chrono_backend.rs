//! `chrono` 日期与日期时间类型的字段提取实现。

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Offset, TimeZone, Timelike};

use crate::{
    error::TimeError,
    format::{
        FormattableDate, FormattableDateTime,
        sealed::{DateSealed, DateTimeSealed, RawDate, RawDateTime, RawTime},
    },
    offset::TimeZoneOffset,
};

/// 将 Chrono 的日期与时间组件转换为统一原始字段元组，并拒绝闰秒表示。
fn extract_chrono_datetime(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    nanosecond: u32,
) -> Result<(RawDate, RawTime), TimeError> {
    // Chrono 用 `nanosecond >= 1_000_000_000` 表示闰秒，统一模板不支持该内部表示。
    if nanosecond >= 1_000_000_000 {
        return Err(TimeError::UnsupportedLeapSecond);
    }
    Ok((
        (year, month as u8, day as u8),
        (hour as u8, minute as u8, second as u8, nanosecond),
    ))
}

impl DateSealed for NaiveDate {
    fn extract_date(&self) -> Result<RawDate, TimeError> {
        Ok((self.year(), self.month() as u8, self.day() as u8))
    }
}

impl FormattableDate for NaiveDate {}

impl DateTimeSealed for NaiveDateTime {
    fn extract_datetime(&self) -> Result<RawDateTime, TimeError> {
        let (date, time) = extract_chrono_datetime(
            self.year(),
            self.month(),
            self.day(),
            self.hour(),
            self.minute(),
            self.second(),
            self.nanosecond(),
        )?;
        Ok((date, time, None))
    }
}

impl FormattableDateTime for NaiveDateTime {}

impl<Tz: TimeZone> DateTimeSealed for DateTime<Tz> {
    fn extract_datetime(&self) -> Result<RawDateTime, TimeError> {
        let (date, time) = extract_chrono_datetime(
            self.year(),
            self.month(),
            self.day(),
            self.hour(),
            self.minute(),
            self.second(),
            self.nanosecond(),
        )?;
        let offset = TimeZoneOffset::from_seconds(self.offset().fix().local_minus_utc())?;
        Ok((date, time, Some(offset)))
    }
}

impl<Tz: TimeZone> FormattableDateTime for DateTime<Tz> {}
