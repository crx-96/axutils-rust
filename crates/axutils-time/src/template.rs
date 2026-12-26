//! 预编译日期时间模板与零分配常用标准模板常量。

use std::{fmt::Write as _, str::FromStr};

use crate::{
    error::{TimeError, TimeFormatToken, TimeValueKind},
    offset::{TimeZoneOffset, push_2digits},
};

/// 统一日期模板渲染所需的公历年月日字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DateFields {
    /// 公历年份，允许负年。
    pub(crate) year: i32,
    /// 公历月份，取值范围 `1..=12`。
    pub(crate) month: u8,
    /// 公历日期，取值范围 `1..=31`。
    pub(crate) day: u8,
}

/// 统一日期模板渲染所需的日内时分秒与纳秒字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RenderValue {
    /// 仅包含年月日的日期值。
    Date(DateFields),
    /// 不含 UTC 偏移的日期时间值。
    DateTime(DateFields, TimeFields),
    /// 附带固定 UTC 偏移的日期时间值。
    DateTimeWithOffset(DateFields, TimeFields, TimeZoneOffset),
}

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

/// 内部已识别的合法模板 token，排除仅用于错误报告的 `UnknownAscii`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

    /// 返回该 token 的典型输出字节宽度，用于预估缓冲区容量。
    const fn estimated_width(self) -> usize {
        match self {
            Self::Year => 4,
            Self::Month | Self::Day | Self::Hour | Self::Minute | Self::Second => 2,
            Self::Millisecond => 3,
            // 覆盖最常见的 `±HH:MM` 偏移宽度。
            Self::Offset => 6,
        }
    }

    /// 判断该 token 是否依赖时间字段（时/分/秒/毫秒）。
    const fn is_time(self) -> bool {
        matches!(
            self,
            Self::Hour | Self::Minute | Self::Second | Self::Millisecond
        )
    }

    /// 判断该 token 是否依赖固定 UTC 偏移字段。
    const fn is_offset(self) -> bool {
        matches!(self, Self::Offset)
    }

    /// 判断该 token 是否兼容指定的值类别。
    const fn supports(self, kind: TimeValueKind) -> bool {
        matches!(
            (self, kind),
            (Self::Year | Self::Month | Self::Day, _)
                | (
                    Self::Hour | Self::Minute | Self::Second | Self::Millisecond,
                    TimeValueKind::DateTime | TimeValueKind::DateTimeWithOffset,
                )
                | (Self::Offset, TimeValueKind::DateTimeWithOffset)
        )
    }
}

/// 编译期静态模板片段，仅借用 `'static` 字符串以支持 `const` 定义且零堆分配。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StaticSegment {
    /// 原样输出的静态字面量。
    Literal(&'static str),
    /// 合法占位符 token 及其在原模板中的字节位置。
    Token {
        /// 识别出的 token。
        token: SupportedToken,
        /// 在原模板中的起始字节偏移。
        position: usize,
    },
}

/// 运行时动态编译得到的模板片段，持有合并后的字面量文本。
#[derive(Debug, Clone, PartialEq, Eq)]
enum DynamicSegment {
    /// 原样输出的合并字面量。
    Literal(String),
    /// 合法占位符 token 及其在原模板中的字节位置。
    Token {
        /// 识别出的 token。
        token: SupportedToken,
        /// 在原模板中的起始字节偏移。
        position: usize,
    },
}

/// 模板内部存储形态：静态切片零分配，动态编译按需持有堆切片。
#[derive(Debug, Clone, PartialEq, Eq)]
enum TemplateRepr {
    /// 编译期 `const` 静态模板切片。
    Static(&'static [StaticSegment]),
    /// 运行时解析生成的动态模板切片。
    Dynamic(Box<[DynamicSegment]>),
}

/// 预编译的统一日期时间格式化模板。
///
/// 通过将模板解析提前到编译阶段，重复渲染时只需顺序遍历紧凑片段即可完成输出。
/// 常用标准格式直接提供零堆分配的 `const` 静态常量，如 [`Self::ISO_DATE`]、
/// [`Self::ISO_DATETIME`] 与 [`Self::RFC3339_SECONDS`]。
///
/// # 模板语法
///
/// - `yyyy`：带符号且绝对值至少四位的公历年（例如 `-0004`、`2026`、`12000`）
/// - `MM` / `dd`：两位月 / 日
/// - `HH` / `mm` / `ss`：两位时 / 分 / 秒
/// - `SSS`：截断后的三位毫秒（纳秒除以 `1_000_000`）
/// - `XXX`：UTC 输出 `Z`，其余输出 `±HH:MM`（存在非零秒时为 `±HH:MM:SS`）
/// - 单引号包围的文本按字面量原样输出；连续两个单引号 `''` 表示单个 `'`
/// - 未加引号的 ASCII 字母若不构成上述 token，将在编译期返回 [`TimeError::UnsupportedToken`]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateTimeTemplate {
    /// 已编译片段列表。
    inner: TemplateRepr,
    /// 预估渲染输出字节数，用于减少 `String` 扩容次数。
    estimated_len: usize,
}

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

    /// 由编译期静态片段表构建零堆分配模板。
    const fn from_static(segments: &'static [StaticSegment], estimated_len: usize) -> Self {
        Self {
            inner: TemplateRepr::Static(segments),
            estimated_len,
        }
    }

    /// 解析并预编译动态模板字符串。
    ///
    /// 若模板包含未闭合的单引号字面量，返回 [`TimeError::UnclosedLiteral`]；
    /// 若包含未定义的 ASCII 字母 token，返回 [`TimeError::UnsupportedToken`]。
    /// 连续字面量片段（包括转义单引号 `''` 与引号内文本）会在编译阶段合并，减少渲染期遍历。
    pub fn compile(pattern: &str) -> Result<Self, TimeError> {
        let mut segments = Vec::new();
        let mut estimated_len = 0usize;
        let bytes = pattern.as_bytes();
        let mut index = 0usize;
        let mut literal_start: Option<usize> = None;

        while index < bytes.len() {
            if bytes[index] == b'\'' {
                // `''` 无论在引号内外都输出单个 `'`，且不切换字面量状态。
                if index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                    push_literal_str(&mut segments, "'");
                    estimated_len += 1;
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
                    token_at(&bytes[index..]).ok_or(TimeError::UnsupportedToken {
                        position: index,
                        token: TimeFormatToken::UnknownAscii,
                    })?;
                segments.push(DynamicSegment::Token {
                    token,
                    position: index,
                });
                estimated_len += token.estimated_width();
                index += length;
                continue;
            }

            // 单引号与 ASCII 字母均为单字节 UTF-8，不会落在多字节字符中间，可整段切出。
            let start = index;
            index += 1;
            while index < bytes.len()
                && bytes[index] != b'\''
                && (literal_start.is_some() || !bytes[index].is_ascii_alphabetic())
            {
                index += 1;
            }
            let slice = &pattern[start..index];
            push_literal_str(&mut segments, slice);
            estimated_len += slice.len();
        }

        if let Some(position) = literal_start {
            return Err(TimeError::UnclosedLiteral { position });
        }

        Ok(Self {
            inner: TemplateRepr::Dynamic(segments.into_boxed_slice()),
            estimated_len,
        })
    }

    /// 校验当前模板中的所有 token 是否兼容指定的时间值类别，不执行字符串分配。
    pub fn validate_for(&self, value_kind: TimeValueKind) -> Result<(), TimeError> {
        self.for_each_token(|token, position| {
            if !token.supports(value_kind) {
                return Err(TimeError::TokenNotSupportedForValue {
                    position,
                    token: token.into_public(),
                    value_kind,
                });
            }
            Ok(())
        })
    }

    /// 判断模板是否包含任意时间字段占位符（`HH`、`mm`、`ss` 或 `SSS`）。
    pub fn requires_time(&self) -> bool {
        let mut found = false;
        let _ = self.for_each_token(|token, _| {
            if token.is_time() {
                found = true;
            }
            Ok(())
        });
        found
    }

    /// 判断模板是否包含固定 UTC 偏移占位符（`XXX`）。
    pub fn requires_offset(&self) -> bool {
        let mut found = false;
        let _ = self.for_each_token(|token, _| {
            if token.is_offset() {
                found = true;
            }
            Ok(())
        });
        found
    }

    /// 按已校验的值类别执行模板渲染。
    pub(crate) fn render(&self, value: RenderValue) -> Result<String, TimeError> {
        let mut output = String::with_capacity(self.estimated_len);
        match &self.inner {
            TemplateRepr::Static(segments) => {
                for segment in *segments {
                    match *segment {
                        StaticSegment::Literal(text) => output.push_str(text),
                        StaticSegment::Token { token, position } => {
                            render_token(&mut output, token, value, position)?;
                        }
                    }
                }
            }
            TemplateRepr::Dynamic(segments) => {
                for segment in segments.iter() {
                    match segment {
                        DynamicSegment::Literal(text) => output.push_str(text),
                        DynamicSegment::Token { token, position } => {
                            render_token(&mut output, *token, value, *position)?;
                        }
                    }
                }
            }
        }
        Ok(output)
    }

    /// 遍历模板中的全部 token 片段，供校验与能力探测复用。
    fn for_each_token(
        &self,
        mut visitor: impl FnMut(SupportedToken, usize) -> Result<(), TimeError>,
    ) -> Result<(), TimeError> {
        match &self.inner {
            TemplateRepr::Static(segments) => {
                for segment in *segments {
                    if let StaticSegment::Token { token, position } = *segment {
                        visitor(token, position)?;
                    }
                }
            }
            TemplateRepr::Dynamic(segments) => {
                for segment in segments.iter() {
                    if let DynamicSegment::Token { token, position } = *segment {
                        visitor(token, position)?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl FromStr for DateTimeTemplate {
    type Err = TimeError;

    /// 通过 [`DateTimeTemplate::compile`] 解析模板字符串。
    fn from_str(pattern: &str) -> Result<Self, Self::Err> {
        Self::compile(pattern)
    }
}

/// 若末尾已是字面量片段则直接追加，避免产生碎片化的相邻字面量节点。
fn push_literal_str(segments: &mut Vec<DynamicSegment>, text: &str) {
    if let Some(DynamicSegment::Literal(existing)) = segments.last_mut() {
        existing.push_str(text);
    } else {
        segments.push(DynamicSegment::Literal(text.to_owned()));
    }
}

/// 匹配输入字节前缀对应的合法模板 token 及其长度。
fn token_at(input: &[u8]) -> Option<(SupportedToken, usize)> {
    match *input.first()? {
        b'y' if input.starts_with(b"yyyy") => Some((SupportedToken::Year, 4)),
        b'S' if input.starts_with(b"SSS") => Some((SupportedToken::Millisecond, 3)),
        b'X' if input.starts_with(b"XXX") => Some((SupportedToken::Offset, 3)),
        b'M' if input.starts_with(b"MM") => Some((SupportedToken::Month, 2)),
        b'd' if input.starts_with(b"dd") => Some((SupportedToken::Day, 2)),
        b'H' if input.starts_with(b"HH") => Some((SupportedToken::Hour, 2)),
        b'm' if input.starts_with(b"mm") => Some((SupportedToken::Minute, 2)),
        b's' if input.starts_with(b"ss") => Some((SupportedToken::Second, 2)),
        _ => None,
    }
}

/// 校验 token 与值类别的兼容性并将对应字段写入输出缓冲区。
fn render_token(
    output: &mut String,
    token: SupportedToken,
    value: RenderValue,
    position: usize,
) -> Result<(), TimeError> {
    match (token, value) {
        (
            SupportedToken::Year,
            RenderValue::Date(date)
            | RenderValue::DateTime(date, _)
            | RenderValue::DateTimeWithOffset(date, _, _),
        ) => push_year(output, date.year),
        (
            SupportedToken::Month,
            RenderValue::Date(date)
            | RenderValue::DateTime(date, _)
            | RenderValue::DateTimeWithOffset(date, _, _),
        ) => push_2digits(output, date.month),
        (
            SupportedToken::Day,
            RenderValue::Date(date)
            | RenderValue::DateTime(date, _)
            | RenderValue::DateTimeWithOffset(date, _, _),
        ) => push_2digits(output, date.day),
        (
            SupportedToken::Hour,
            RenderValue::DateTime(_, time) | RenderValue::DateTimeWithOffset(_, time, _),
        ) => push_2digits(output, time.hour),
        (
            SupportedToken::Minute,
            RenderValue::DateTime(_, time) | RenderValue::DateTimeWithOffset(_, time, _),
        ) => push_2digits(output, time.minute),
        (
            SupportedToken::Second,
            RenderValue::DateTime(_, time) | RenderValue::DateTimeWithOffset(_, time, _),
        ) => push_2digits(output, time.second),
        (
            SupportedToken::Millisecond,
            RenderValue::DateTime(_, time) | RenderValue::DateTimeWithOffset(_, time, _),
        ) => push_3digits(output, (time.nanosecond / 1_000_000) as u16),
        (SupportedToken::Offset, RenderValue::DateTimeWithOffset(_, _, offset)) => {
            offset.write_iso8601(output);
        }
        _ => {
            return Err(TimeError::TokenNotSupportedForValue {
                position,
                token: token.into_public(),
                value_kind: value.kind(),
            });
        }
    }
    Ok(())
}

/// 将三位无符号整数按十进制前导补零写入输出缓冲区。
#[inline]
fn push_3digits(output: &mut String, value: u16) {
    debug_assert!(value < 1000);
    output.push((b'0' + (value / 100) as u8) as char);
    output.push((b'0' + ((value / 10) % 10) as u8) as char);
    output.push((b'0' + (value % 10) as u8) as char);
}

/// 写入至少四位的带符号公历年份。
fn push_year(output: &mut String, year: i32) {
    let abs = if year < 0 {
        output.push('-');
        year.unsigned_abs()
    } else {
        year as u32
    };
    if abs < 10_000 {
        output.push((b'0' + (abs / 1_000) as u8) as char);
        output.push((b'0' + ((abs / 100) % 10) as u8) as char);
        output.push((b'0' + ((abs / 10) % 10) as u8) as char);
        output.push((b'0' + (abs % 10) as u8) as char);
    } else {
        // 超过四位数的远古/远未来年份回退到标准格式化，避免截断高位。
        let _ = write!(output, "{abs:04}");
    }
}
