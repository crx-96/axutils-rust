//! `time` crate 日期与日期时间类型的字段提取实现。

use time::{Date, OffsetDateTime, PrimitiveDateTime};

use crate::{
    error::TimeError,
    format::{
        FormattableDate, FormattableDateTime,
        sealed::{DateSealed, DateTimeSealed, RawDate, RawDateTime},
    },
    offset::TimeZoneOffset,
};

impl DateSealed for Date {
    fn extract_date(&self) -> Result<RawDate, TimeError> {
        Ok((self.year(), self.month() as u8, self.day()))
    }
}

impl FormattableDate for Date {}

impl DateTimeSealed for PrimitiveDateTime {
    fn extract_datetime(&self) -> Result<RawDateTime, TimeError> {
        Ok((
            (self.year(), self.month() as u8, self.day()),
            (self.hour(), self.minute(), self.second(), self.nanosecond()),
            None,
        ))
    }
}

impl FormattableDateTime for PrimitiveDateTime {}

impl DateTimeSealed for OffsetDateTime {
    fn extract_datetime(&self) -> Result<RawDateTime, TimeError> {
        let offset = TimeZoneOffset::from_seconds(self.offset().whole_seconds())?;
        Ok((
            (self.year(), self.month() as u8, self.day()),
            (self.hour(), self.minute(), self.second(), self.nanosecond()),
            Some(offset),
        ))
    }
}

impl FormattableDateTime for OffsetDateTime {}
