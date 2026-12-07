use super::facade::TimeUtils;
use ::time::{Date, PrimitiveDateTime};

use super::TimeZoneOffset;
use super::template::{
    DATE_TEMPLATE, DATETIME_TEMPLATE, DateFields, RenderValue, TimeFields, TimeFormatError, render,
};

impl TimeUtils {
    /// 使用统一模板格式化 `time::Date`；`None` 使用 `yyyy-MM-dd`。
    ///
    /// 可用 token 为 `yyyy`、`MM`、`dd`；ASCII 字母字面量须使用单引号，`''` 表示单引号。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::utils::TimeUtils;
    /// use time::{Date, Month};
    ///
    /// let date = Date::from_calendar_date(2024, Month::February, 29).unwrap();
    /// assert_eq!(TimeUtils::format_date_time(date, None).unwrap(), "2024-02-29");
    /// ```
    pub fn format_date_time(
        value: Date,
        template: Option<&str>,
    ) -> Result<String, TimeFormatError> {
        render(
            template.unwrap_or(DATE_TEMPLATE),
            RenderValue::Date(date_fields(value)),
        )
    }

    /// 格式化可选 `time::Date`；输入为 `None` 或模板错误均返回 `None`。
    ///
    /// `None` 使用 `yyyy-MM-dd`；仅可用 `yyyy`、`MM`、`dd`，ASCII 字母字面量须以单引号包围，
    /// `''` 表示单引号。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::utils::TimeUtils;
    /// use time::{Date, Month};
    ///
    /// assert_eq!(TimeUtils::format_option_date_time(None, None), None);
    /// ```
    pub fn format_option_date_time(value: Option<Date>, template: Option<&str>) -> Option<String> {
        value.and_then(|value| Self::format_date_time(value, template).ok())
    }

    /// 使用统一模板格式化 `time::PrimitiveDateTime`。
    ///
    /// `None` 使用 `yyyy-MM-dd HH:mm:ss`；`SSS` 截断纳秒，`XXX` 不可用。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::utils::TimeUtils;
    /// use time::{Date, Month};
    ///
    /// let date = Date::from_calendar_date(2024, Month::February, 29).unwrap();
    /// let value = date.with_hms(1, 2, 3).unwrap();
    /// assert_eq!(TimeUtils::format_datetime_time(value, None).unwrap(), "2024-02-29 01:02:03");
    /// ```
    pub fn format_datetime_time(
        value: PrimitiveDateTime,
        template: Option<&str>,
    ) -> Result<String, TimeFormatError> {
        let (date, time) = datetime_fields(value);
        render(
            template.unwrap_or(DATETIME_TEMPLATE),
            RenderValue::DateTime(date, time),
        )
    }

    /// 格式化可选 `time::PrimitiveDateTime`；输入为 `None` 或模板错误均返回 `None`。
    ///
    /// `None` 使用 `yyyy-MM-dd HH:mm:ss`；可用 `yyyy`、`MM`、`dd`、`HH`、`mm`、`ss`、`SSS`。
    /// `SSS` 截断纳秒，`XXX` 不可用；ASCII 字母字面量须以单引号包围。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::utils::TimeUtils;
    /// use time::{Date, Month};
    ///
    /// assert_eq!(TimeUtils::format_option_datetime_time(None, None), None);
    /// ```
    pub fn format_option_datetime_time(
        value: Option<PrimitiveDateTime>,
        template: Option<&str>,
    ) -> Option<String> {
        value.and_then(|value| Self::format_datetime_time(value, template).ok())
    }

    /// 使用统一模板格式化 `time::PrimitiveDateTime` 及固定偏移。
    ///
    /// `template` 为 `None` 时使用 `yyyy-MM-dd HH:mm:ss`；`offset` 为 `None` 时使用默认
    /// `+08:00`。偏移不会转换原日期时间字段；需要输出偏移时，可显式在模板中使用 `XXX`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::utils::TimeUtils;
    /// use time::{Date, Month};
    ///
    /// let date = Date::from_calendar_date(2024, Month::February, 29).unwrap();
    /// let value = date.with_hms(1, 2, 3).unwrap();
    /// assert_eq!(
    ///     TimeUtils::format_datetime_with_offset_time(value, None, None).unwrap(),
    ///     "2024-02-29 01:02:03",
    /// );
    /// ```
    pub fn format_datetime_with_offset_time(
        value: PrimitiveDateTime,
        offset: Option<TimeZoneOffset>,
        template: Option<&str>,
    ) -> Result<String, TimeFormatError> {
        let (date, time) = datetime_fields(value);
        render(
            template.unwrap_or(DATETIME_TEMPLATE),
            RenderValue::DateTimeWithOffset(date, time, offset.unwrap_or_default()),
        )
    }

    /// 格式化可选 `time::PrimitiveDateTime` 与固定偏移；输入为 `None` 或模板错误均返回 `None`。
    ///
    /// `template` 为 `None` 时使用 `yyyy-MM-dd HH:mm:ss`；`offset` 为 `None` 时使用 `+08:00`。
    /// 需要输出偏移时，可显式使用 `XXX`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::utils::TimeUtils;
    ///
    /// assert_eq!(
    ///     TimeUtils::format_option_datetime_with_offset_time(None, None, None),
    ///     None,
    /// );
    /// ```
    pub fn format_option_datetime_with_offset_time(
        value: Option<PrimitiveDateTime>,
        offset: Option<TimeZoneOffset>,
        template: Option<&str>,
    ) -> Option<String> {
        value.and_then(|value| Self::format_datetime_with_offset_time(value, offset, template).ok())
    }
}
/// 从 `time::Date` 提取公历年月日字段。
fn date_fields(value: Date) -> DateFields {
    DateFields {
        year: value.year(),
        month: value.month() as u8,
        day: value.day(),
    }
}

/// 从 `time::PrimitiveDateTime` 提取日期与时间字段。
fn datetime_fields(value: PrimitiveDateTime) -> (DateFields, TimeFields) {
    (
        DateFields {
            year: value.year(),
            month: value.month() as u8,
            day: value.day(),
        },
        TimeFields {
            hour: value.hour(),
            minute: value.minute(),
            second: value.second(),
            nanosecond: value.nanosecond(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::time::{Date, Month};

    #[test]
    fn formats_time_values_and_option_contracts() {
        let date = Date::from_calendar_date(-4, Month::February, 29).unwrap();
        let value = date.with_hms_nano(0, 3, 4, 987_654_321).unwrap();
        assert_eq!(
            TimeUtils::format_date_time(date, None).unwrap(),
            "-0004-02-29"
        );
        assert_eq!(
            TimeUtils::format_datetime_time(value, Some("yyyy-MM-dd HH:mm:ss.SSS")).unwrap(),
            "-0004-02-29 00:03:04.987"
        );
        assert_eq!(
            TimeUtils::format_option_date_time(Some(date), None),
            Some("-0004-02-29".to_owned())
        );
        assert_eq!(TimeUtils::format_option_datetime_time(None, None), None);
        assert_eq!(
            TimeUtils::format_option_datetime_time(Some(value), Some("XXX")),
            None
        );
        assert_eq!(
            TimeUtils::format_datetime_with_offset_time(value, None, None).unwrap(),
            "-0004-02-29 00:03:04"
        );
        assert_eq!(
            TimeUtils::format_option_datetime_with_offset_time(Some(value), None, Some("XXX")),
            Some("+08:00".to_owned())
        );
        assert_eq!(
            TimeUtils::format_datetime_with_offset_time(
                value,
                Some(TimeZoneOffset::UTC),
                Some("yyyy-MM-dd HH:mm:ss XXX")
            )
            .unwrap(),
            "-0004-02-29 00:03:04 Z"
        );
    }

    #[cfg(not(any(feature = "chrono", feature = "jiff")))]
    #[test]
    fn time_entries_format_dates_and_datetimes() {
        let date = Date::from_calendar_date(2024, Month::February, 29).unwrap();
        let value = date.with_hms(1, 2, 3).unwrap();
        assert_eq!(
            TimeUtils::format_date_time(date, None).unwrap(),
            "2024-02-29"
        );
        assert_eq!(
            TimeUtils::format_option_date_time(Some(date), None),
            Some("2024-02-29".to_owned())
        );
        assert_eq!(
            TimeUtils::format_datetime_time(value, None).unwrap(),
            "2024-02-29 01:02:03"
        );
        assert_eq!(TimeUtils::format_option_datetime_time(None, None), None);
        assert_eq!(
            TimeUtils::format_datetime_with_offset_time(value, None, None).unwrap(),
            "2024-02-29 01:02:03"
        );
        assert_eq!(
            TimeUtils::format_option_datetime_with_offset_time(Some(value), None, Some("XXX")),
            Some("+08:00".to_owned())
        );
    }
}
