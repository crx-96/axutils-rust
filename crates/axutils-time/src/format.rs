//! 封闭 trait [`FormattableDate`] / [`FormattableDateTime`] 与统一格式化入口。

use crate::{
    error::TimeError,
    offset::TimeZoneOffset,
    template::{DateFields, DateTimeTemplate, RenderValue, TimeFields},
};

/// 私有封闭模块：阻止下游 crate 自行实现格式化 trait，保证字段提取不变量统一受控。
pub(crate) mod sealed {
    use crate::{error::TimeError, offset::TimeZoneOffset};

    /// 原始公历年月日元组 `(year, month, day)`。
    pub(crate) type RawDate = (i32, u8, u8);

    /// 原始日内时间元组 `(hour, minute, second, nanosecond)`。
    pub(crate) type RawTime = (u8, u8, u8, u32);

    /// 原始日期时间与可选固定偏移三元组。
    pub(crate) type RawDateTime = (RawDate, RawTime, Option<TimeZoneOffset>);

    /// 封闭日期字段提取契约，返回 `(year, month, day)`。
    pub trait DateSealed {
        /// 提取公历年、月、日字段。
        fn extract_date(&self) -> Result<RawDate, TimeError>;
    }

    /// 封闭日期时间与可选偏移字段提取契约。
    pub trait DateTimeSealed {
        /// 提取公历日期、时间及可选固定 UTC 偏移。
        fn extract_datetime(&self) -> Result<RawDateTime, TimeError>;
    }
}

/// 可提取公历年月日字段并交给 [`format_date`] 格式化的日期类型。
///
/// 该 trait 为 Sealed Trait，仅由本 crate 按启用的 feature 为 `chrono::NaiveDate`、
/// `time::Date` 与 `jiff::civil::Date` 实现。
#[allow(private_bounds)]
pub trait FormattableDate: sealed::DateSealed {}

/// 可提取公历日期、时间与可选固定 UTC 偏移并交给 [`format_datetime`] 格式化的类型。
///
/// 该 trait 为 Sealed Trait，仅由本 crate 按启用的 feature 为 `chrono`、`time`、`jiff`
/// 的日期时间类型及 [`WithOffset`] 包装类型实现。
#[allow(private_bounds)]
pub trait FormattableDateTime: sealed::DateTimeSealed {}

/// 为无偏移日期时间附加固定 [`TimeZoneOffset`] 的轻量包装类型。
///
/// 偏移仅附加到原始日期时间字段供 `XXX` 占位符输出，不执行任何时区换算。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WithOffset<T> {
    /// 被包装的日期时间值。
    value: T,
    /// 附加的固定 UTC 偏移。
    offset: TimeZoneOffset,
}

impl<T> WithOffset<T> {
    /// 绑定日期时间值与显式固定偏移。
    pub const fn new(value: T, offset: TimeZoneOffset) -> Self {
        Self { value, offset }
    }

    /// 绑定日期时间值与默认固定偏移 [`TimeZoneOffset::DEFAULT`]（`+08:00`）。
    pub const fn with_default_offset(value: T) -> Self {
        Self {
            value,
            offset: TimeZoneOffset::DEFAULT,
        }
    }

    /// 返回被包装值的不可变引用。
    pub const fn value(&self) -> &T {
        &self.value
    }

    /// 返回附加的固定 UTC 偏移。
    pub const fn offset(&self) -> TimeZoneOffset {
        self.offset
    }

    /// 拆解包装并返回内部日期时间值。
    pub fn into_inner(self) -> T {
        self.value
    }
}

impl<T: sealed::DateTimeSealed> sealed::DateTimeSealed for WithOffset<T> {
    fn extract_datetime(&self) -> Result<sealed::RawDateTime, TimeError> {
        let (date, time, _) = self.value.extract_datetime()?;
        Ok((date, time, Some(self.offset)))
    }
}

impl<T: FormattableDateTime> FormattableDateTime for WithOffset<T> {}

/// 使用预编译模板格式化日期值。
///
/// 仅允许 `yyyy`、`MM`、`dd` 占位符；包含时间或偏移 token 时返回
/// [`TimeError::TokenNotSupportedForValue`]。
pub fn format_date<T: FormattableDate>(
    value: &T,
    template: &DateTimeTemplate,
) -> Result<String, TimeError> {
    let (year, month, day) = value.extract_date()?;
    template.render(RenderValue::Date(DateFields { year, month, day }))
}

/// 格式化可选日期值；输入为 `None` 或格式化失败时均返回 `None`。
pub fn format_option_date<T: FormattableDate>(
    value: Option<&T>,
    template: &DateTimeTemplate,
) -> Option<String> {
    value.and_then(|value| format_date(value, template).ok())
}

/// 使用预编译模板格式化日期时间值。
///
/// 若 `value` 自带固定偏移（如 [`WithOffset`]、`chrono::DateTime`、`time::OffsetDateTime`
/// ），`XXX` 占位符会直接输出该偏移；若为无偏移类型，`XXX` 会返回
/// [`TimeError::TokenNotSupportedForValue`]。
pub fn format_datetime<T: FormattableDateTime>(
    value: &T,
    template: &DateTimeTemplate,
) -> Result<String, TimeError> {
    let ((year, month, day), (hour, minute, second, nanosecond), offset) =
        value.extract_datetime()?;
    let date = DateFields { year, month, day };
    let time = TimeFields {
        hour,
        minute,
        second,
        nanosecond,
    };
    let render_value = match offset {
        Some(offset) => RenderValue::DateTimeWithOffset(date, time, offset),
        None => RenderValue::DateTime(date, time),
    };
    template.render(render_value)
}

/// 格式化可选日期时间值；输入为 `None` 或格式化失败时均返回 `None`。
pub fn format_option_datetime<T: FormattableDateTime>(
    value: Option<&T>,
    template: &DateTimeTemplate,
) -> Option<String> {
    value.and_then(|value| format_datetime(value, template).ok())
}

/// 使用预编译模板和显式固定偏移格式化日期时间值。
///
/// `offset` 为 `None` 时使用 [`TimeZoneOffset::DEFAULT`]（`+08:00`）；偏移仅附加到原字段，
/// 不执行时区转换，覆盖值自身可能携带的偏移。
pub fn format_datetime_with_offset<T: FormattableDateTime>(
    value: &T,
    offset: Option<TimeZoneOffset>,
    template: &DateTimeTemplate,
) -> Result<String, TimeError> {
    let ((year, month, day), (hour, minute, second, nanosecond), _) = value.extract_datetime()?;
    template.render(RenderValue::DateTimeWithOffset(
        DateFields { year, month, day },
        TimeFields {
            hour,
            minute,
            second,
            nanosecond,
        },
        offset.unwrap_or_default(),
    ))
}

/// 格式化可选带固定偏移的日期时间值；输入为 `None` 或格式化失败时均返回 `None`。
pub fn format_option_datetime_with_offset<T: FormattableDateTime>(
    value: Option<&T>,
    offset: Option<TimeZoneOffset>,
    template: &DateTimeTemplate,
) -> Option<String> {
    value.and_then(|value| format_datetime_with_offset(value, offset, template).ok())
}
