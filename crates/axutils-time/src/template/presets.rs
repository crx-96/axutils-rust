//! [`DateTimeTemplate`] 零堆分配编译期标准模板常量与静态片段表。

use super::{DateTimeTemplate, StaticSegment, SupportedToken};

/// 静态 `yyyy-MM-dd` 片段表。
const ISO_DATE_SEGMENTS: &[StaticSegment] = &[
    StaticSegment::Token {
        token: SupportedToken::Year,
        position: 0,
    },
    StaticSegment::Literal("-"),
    StaticSegment::Token {
        token: SupportedToken::Month,
        position: 5,
    },
    StaticSegment::Literal("-"),
    StaticSegment::Token {
        token: SupportedToken::Day,
        position: 8,
    },
];

/// 静态 `yyyy-MM-dd HH:mm:ss` 片段表。
const ISO_DATETIME_SEGMENTS: &[StaticSegment] = &[
    StaticSegment::Token {
        token: SupportedToken::Year,
        position: 0,
    },
    StaticSegment::Literal("-"),
    StaticSegment::Token {
        token: SupportedToken::Month,
        position: 5,
    },
    StaticSegment::Literal("-"),
    StaticSegment::Token {
        token: SupportedToken::Day,
        position: 8,
    },
    StaticSegment::Literal(" "),
    StaticSegment::Token {
        token: SupportedToken::Hour,
        position: 11,
    },
    StaticSegment::Literal(":"),
    StaticSegment::Token {
        token: SupportedToken::Minute,
        position: 14,
    },
    StaticSegment::Literal(":"),
    StaticSegment::Token {
        token: SupportedToken::Second,
        position: 17,
    },
];

/// 静态 `yyyy-MM-dd HH:mm:ss.SSS` 片段表。
const ISO_DATETIME_MILLIS_SEGMENTS: &[StaticSegment] = &[
    StaticSegment::Token {
        token: SupportedToken::Year,
        position: 0,
    },
    StaticSegment::Literal("-"),
    StaticSegment::Token {
        token: SupportedToken::Month,
        position: 5,
    },
    StaticSegment::Literal("-"),
    StaticSegment::Token {
        token: SupportedToken::Day,
        position: 8,
    },
    StaticSegment::Literal(" "),
    StaticSegment::Token {
        token: SupportedToken::Hour,
        position: 11,
    },
    StaticSegment::Literal(":"),
    StaticSegment::Token {
        token: SupportedToken::Minute,
        position: 14,
    },
    StaticSegment::Literal(":"),
    StaticSegment::Token {
        token: SupportedToken::Second,
        position: 17,
    },
    StaticSegment::Literal("."),
    StaticSegment::Token {
        token: SupportedToken::Millisecond,
        position: 20,
    },
];

/// 静态 `yyyy-MM-dd'T'HH:mm:ssXXX` 片段表。
const RFC3339_SECONDS_SEGMENTS: &[StaticSegment] = &[
    StaticSegment::Token {
        token: SupportedToken::Year,
        position: 0,
    },
    StaticSegment::Literal("-"),
    StaticSegment::Token {
        token: SupportedToken::Month,
        position: 5,
    },
    StaticSegment::Literal("-"),
    StaticSegment::Token {
        token: SupportedToken::Day,
        position: 8,
    },
    StaticSegment::Literal("T"),
    StaticSegment::Token {
        token: SupportedToken::Hour,
        position: 13,
    },
    StaticSegment::Literal(":"),
    StaticSegment::Token {
        token: SupportedToken::Minute,
        position: 16,
    },
    StaticSegment::Literal(":"),
    StaticSegment::Token {
        token: SupportedToken::Second,
        position: 19,
    },
    StaticSegment::Token {
        token: SupportedToken::Offset,
        position: 21,
    },
];

/// 静态 `yyyy-MM-dd'T'HH:mm:ss.SSSXXX` 片段表。
const RFC3339_MILLIS_SEGMENTS: &[StaticSegment] = &[
    StaticSegment::Token {
        token: SupportedToken::Year,
        position: 0,
    },
    StaticSegment::Literal("-"),
    StaticSegment::Token {
        token: SupportedToken::Month,
        position: 5,
    },
    StaticSegment::Literal("-"),
    StaticSegment::Token {
        token: SupportedToken::Day,
        position: 8,
    },
    StaticSegment::Literal("T"),
    StaticSegment::Token {
        token: SupportedToken::Hour,
        position: 13,
    },
    StaticSegment::Literal(":"),
    StaticSegment::Token {
        token: SupportedToken::Minute,
        position: 16,
    },
    StaticSegment::Literal(":"),
    StaticSegment::Token {
        token: SupportedToken::Second,
        position: 19,
    },
    StaticSegment::Literal("."),
    StaticSegment::Token {
        token: SupportedToken::Millisecond,
        position: 22,
    },
    StaticSegment::Token {
        token: SupportedToken::Offset,
        position: 25,
    },
];

/// 静态 `yyyyMMdd` 片段表。
const COMPACT_DATE_SEGMENTS: &[StaticSegment] = &[
    StaticSegment::Token {
        token: SupportedToken::Year,
        position: 0,
    },
    StaticSegment::Token {
        token: SupportedToken::Month,
        position: 4,
    },
    StaticSegment::Token {
        token: SupportedToken::Day,
        position: 6,
    },
];

/// 静态 `yyyyMMddHHmmss` 片段表。
const COMPACT_DATETIME_SEGMENTS: &[StaticSegment] = &[
    StaticSegment::Token {
        token: SupportedToken::Year,
        position: 0,
    },
    StaticSegment::Token {
        token: SupportedToken::Month,
        position: 4,
    },
    StaticSegment::Token {
        token: SupportedToken::Day,
        position: 6,
    },
    StaticSegment::Token {
        token: SupportedToken::Hour,
        position: 8,
    },
    StaticSegment::Token {
        token: SupportedToken::Minute,
        position: 10,
    },
    StaticSegment::Token {
        token: SupportedToken::Second,
        position: 12,
    },
];

/// 静态 `HH:mm:ss` 片段表。
const TIME_SECONDS_SEGMENTS: &[StaticSegment] = &[
    StaticSegment::Token {
        token: SupportedToken::Hour,
        position: 0,
    },
    StaticSegment::Literal(":"),
    StaticSegment::Token {
        token: SupportedToken::Minute,
        position: 3,
    },
    StaticSegment::Literal(":"),
    StaticSegment::Token {
        token: SupportedToken::Second,
        position: 6,
    },
];

/// 静态 `HH:mm:ss.SSS` 片段表。
const TIME_MILLIS_SEGMENTS: &[StaticSegment] = &[
    StaticSegment::Token {
        token: SupportedToken::Hour,
        position: 0,
    },
    StaticSegment::Literal(":"),
    StaticSegment::Token {
        token: SupportedToken::Minute,
        position: 3,
    },
    StaticSegment::Literal(":"),
    StaticSegment::Token {
        token: SupportedToken::Second,
        position: 6,
    },
    StaticSegment::Literal("."),
    StaticSegment::Token {
        token: SupportedToken::Millisecond,
        position: 9,
    },
];

/// 静态 `XXX` 片段表。
const OFFSET_ONLY_SEGMENTS: &[StaticSegment] = &[StaticSegment::Token {
    token: SupportedToken::Offset,
    position: 0,
}];

impl DateTimeTemplate {
    /// 默认日期格式 `yyyy-MM-dd`（编译期常量，零堆分配）。
    pub const ISO_DATE: Self = Self::from_static(ISO_DATE_SEGMENTS, 10);

    /// 默认日期时间格式 `yyyy-MM-dd HH:mm:ss`（编译期常量，零堆分配）。
    pub const ISO_DATETIME: Self = Self::from_static(ISO_DATETIME_SEGMENTS, 19);

    /// 带毫秒日期时间格式 `yyyy-MM-dd HH:mm:ss.SSS`（编译期常量，零堆分配）。
    pub const ISO_DATETIME_MILLIS: Self = Self::from_static(ISO_DATETIME_MILLIS_SEGMENTS, 23);

    /// 秒级 RFC 3339 风格格式 `yyyy-MM-dd'T'HH:mm:ssXXX`（编译期常量，零堆分配）。
    pub const RFC3339_SECONDS: Self = Self::from_static(RFC3339_SECONDS_SEGMENTS, 25);

    /// 毫秒级 RFC 3339 风格格式 `yyyy-MM-dd'T'HH:mm:ss.SSSXXX`（编译期常量，零堆分配）。
    pub const RFC3339_MILLIS: Self = Self::from_static(RFC3339_MILLIS_SEGMENTS, 29);

    /// 紧凑日期格式 `yyyyMMdd`（编译期常量，零堆分配）。
    pub const COMPACT_DATE: Self = Self::from_static(COMPACT_DATE_SEGMENTS, 8);

    /// 紧凑日期时间格式 `yyyyMMddHHmmss`（编译期常量，零堆分配）。
    pub const COMPACT_DATETIME: Self = Self::from_static(COMPACT_DATETIME_SEGMENTS, 14);

    /// 秒级时间格式 `HH:mm:ss`（编译期常量，零堆分配）。
    pub const TIME_SECONDS: Self = Self::from_static(TIME_SECONDS_SEGMENTS, 8);

    /// 毫秒级时间格式 `HH:mm:ss.SSS`（编译期常量，零堆分配）。
    pub const TIME_MILLIS: Self = Self::from_static(TIME_MILLIS_SEGMENTS, 12);

    /// 仅输出固定偏移 `XXX`（编译期常量，零堆分配）。
    pub const OFFSET_ONLY: Self = Self::from_static(OFFSET_ONLY_SEGMENTS, 6);
}
