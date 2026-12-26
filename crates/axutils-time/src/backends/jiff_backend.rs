//! `jiff` civil 日期与日期时间类型的字段提取实现。

use jiff::civil::{Date, DateTime};

use crate::{
    error::TimeError,
    format::{
        FormattableDate, FormattableDateTime,
        sealed::{DateSealed, DateTimeSealed, RawDate, RawDateTime},
    },
};

impl DateSealed for Date {
    fn extract_date(&self) -> Result<RawDate, TimeError> {
        Ok((self.year().into(), self.month() as u8, self.day() as u8))
    }
}

impl FormattableDate for Date {}

impl DateTimeSealed for DateTime {
    fn extract_datetime(&self) -> Result<RawDateTime, TimeError> {
        Ok((
            (self.year().into(), self.month() as u8, self.day() as u8),
            (
                self.hour() as u8,
                self.minute() as u8,
                self.second() as u8,
                self.subsec_nanosecond() as u32,
            ),
            None,
        ))
    }
}

impl FormattableDateTime for DateTime {}
