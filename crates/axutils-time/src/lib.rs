//! `axutils-time`：Unix 时间戳、固定 UTC 偏移与预编译日期时间模板格式化子包。
//!
//! 默认零第三方依赖（仅依赖 `axutils-core`），通过正交的 `chrono`、`time`、`jiff`
//! feature 按需为对应生态日期时间类型实现封闭 trait [`FormattableDate`] 与
//! [`FormattableDateTime`]，对外统一提供 [`format_date`]、[`format_datetime`] 及相关入口。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

mod backends;
mod civil;
mod error;
mod format;
mod offset;
mod template;
mod timestamp;

pub use civil::{
    format_unix_micros, format_unix_millis, format_unix_seconds, is_valid_iso_date,
    parse_rfc3339_unix_millis, parse_rfc3339_unix_seconds,
};
pub use error::{TimeError, TimeFormatToken, TimeValueKind};
pub use format::{
    FormattableDate, FormattableDateTime, WithOffset, format_date, format_datetime,
    format_datetime_with_offset, format_option_date, format_option_datetime,
    format_option_datetime_with_offset,
};
pub use offset::TimeZoneOffset;
pub use template::DateTimeTemplate;
pub use timestamp::UnixTimestamp;
