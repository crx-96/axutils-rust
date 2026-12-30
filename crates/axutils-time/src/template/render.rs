//! [`DateTimeTemplate`] 片段渲染与定宽十进制字段格式化。

use std::fmt::Write as _;

use crate::{error::TimeError, offset::push_2digits};

use super::{
    DateTimeTemplate, DynamicSegment, RenderValue, StaticSegment, SupportedToken, TemplateRepr,
};

impl DateTimeTemplate {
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
