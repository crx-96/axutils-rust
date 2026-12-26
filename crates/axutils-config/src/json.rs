//! `serde_json` 后端：显式栈无类型值树构建与单遍深度/重复键受控有类型反序列化。

use std::{cell::Cell, collections::BTreeMap};

use serde::de::{Deserialize, DeserializeOwned, IgnoredAny};
use serde_json::{Deserializer as JsonDeserializer, Error as JsonError};

use crate::{
    depth::{DepthBudgetDeserializer, TypedErrorKind},
    error::ConfigError,
    value::ConfigValue,
};

/// 显式栈帧：替代递归调用以安全构建深层 JSON 无类型值树。
enum JsonFrame {
    /// 正在构建中的 JSON 数组。
    Array {
        /// 已解析完成的元素列表。
        items: Vec<ConfigValue>,
    },
    /// 正在构建中的 JSON 对象。
    Object {
        /// 已解析完成的有序键值对。
        table: BTreeMap<String, ConfigValue>,
        /// 当前正在读取值的字段名。
        pending_key: Option<String>,
    },
}

/// 迭代构建完整 JSON 无类型值树，单遍完成语法、深度上限、重复键与 `i64` 范围校验。
pub(crate) fn parse_value(text: &str, max_depth: usize) -> Result<ConfigValue, ConfigError> {
    let mut cursor = JsonCursor {
        text,
        rest: text,
        max_depth,
    };
    let value = cursor.parse_iterative()?;
    // 根节点之后仅允许合法 JSON 空白字符。
    if cursor.peek().is_some() {
        return Err(cursor.syntax_error());
    }
    Ok(value)
}

/// 有类型 JSON 单遍反序列化：通过 [`DepthBudgetDeserializer`] 单遍同时校验深度、重复键与目标类型。
pub(crate) fn parse<T: DeserializeOwned>(text: &str, max_depth: usize) -> Result<T, ConfigError> {
    let side_error: Cell<Option<TypedErrorKind>> = Cell::new(None);
    let mut deserializer = JsonDeserializer::from_str(text);

    let wrapped = DepthBudgetDeserializer::new(&mut deserializer, max_depth, &side_error, true);
    let value =
        T::deserialize(wrapped).map_err(|error| map_typed_error(&error, max_depth, &side_error))?;
    deserializer
        .end()
        .map_err(|error| map_typed_error(&error, max_depth, &side_error))?;
    Ok(value)
}

/// 将有类型反序列化错误映射为脱敏 [`ConfigError`]，优先提取栈上 [`Cell`] 旁路根因。
fn map_typed_error(
    error: &JsonError,
    max_depth: usize,
    side_error: &Cell<Option<TypedErrorKind>>,
) -> ConfigError {
    if let Some(kind) = side_error.take() {
        return kind.into_config_error();
    }
    if error.to_string().contains("recursion limit") {
        return ConfigError::DepthLimitExceeded { limit: max_depth };
    }
    map_parse_error(error)
}

/// 将原始 `serde_json::Error` 收敛为仅含行列号的脱敏解析错误。
fn map_parse_error(error: &JsonError) -> ConfigError {
    ConfigError::Parse {
        format: "json",
        line: (error.line() != 0).then(|| error.line()),
        column: (error.column() != 0).then(|| error.column()),
    }
}

/// 顺序消费 JSON 分隔符并复用 `serde_json` 解码单个标量与转义字符串键的游标。
struct JsonCursor<'a> {
    /// 完整输入文本，仅用于出错时换算原始文档行列号。
    text: &'a str,
    /// 尚未消费的输入后缀（始终位于 UTF-8 字符边界）。
    rest: &'a str,
    /// 包含根容器在内的最大嵌套层数。
    max_depth: usize,
}

impl<'a> JsonCursor<'a> {
    /// 跳过 JSON 规范允许的四种空白，返回下一个字节。
    fn peek(&mut self) -> Option<u8> {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\r', '\n']);
        self.rest.as_bytes().first().copied()
    }

    /// 当下一个非空白字节等于 `delimiter` 时消费它。
    fn take(&mut self, delimiter: u8) -> bool {
        if self.peek() == Some(delimiter) {
            self.rest = &self.rest[1..];
            return true;
        }
        false
    }

    /// 将当前后缀相对位置换算为原始文档的一基行列号（绝不携带原文片段）。
    fn error_at(&self, line: usize, column: usize) -> ConfigError {
        let prefix = &self.text[..self.text.len() - self.rest.len()];
        let column = if line == 1 {
            column + prefix.rsplit('\n').next().unwrap_or_default().len()
        } else {
            column
        };
        ConfigError::Parse {
            format: "json",
            line: Some(prefix.bytes().filter(|&b| b == b'\n').count() + line),
            column: (column != 0).then_some(column),
        }
    }

    /// 在当前位置构造语法错误。
    fn syntax_error(&self) -> ConfigError {
        self.error_at(1, usize::from(!self.rest.is_empty()))
    }

    /// 使用 `serde_json` 校验并解码单个标量，按其实际消费字节推进游标。
    fn scalar<T: Deserialize<'a>>(&mut self) -> Result<T, ConfigError> {
        let mut tokens = JsonDeserializer::from_str(self.rest).into_iter::<T>();
        let value = tokens
            .next()
            .ok_or_else(|| self.syntax_error())?
            .map_err(|error| self.error_at(error.line(), error.column()))?;
        self.rest = &self.rest[tokens.byte_offset()..];
        Ok(value)
    }

    /// 按原始数字字面量区分 `i64` 与 `f64`，保留 `-0.0` 符号且不受 `arbitrary_precision` 影响。
    fn number(&mut self, key: &str) -> Result<ConfigValue, ConfigError> {
        let start = self.rest;
        self.scalar::<IgnoredAny>()?;
        let token = &start[..start.len() - self.rest.len()];
        if token == "-0" || token.contains(['.', 'e', 'E']) {
            self.rest = start;
            self.scalar().map(ConfigValue::Float)
        } else {
            token.parse::<i64>().map(ConfigValue::Integer).map_err(|_| {
                ConfigError::ValueOutOfRange {
                    key: key.to_owned(),
                }
            })
        }
    }

    /// 从显式栈中查找最近的外层对象键名，供数字越界错误提供脱敏字段上下文。
    fn nearest_key(stack: &[JsonFrame]) -> &str {
        for frame in stack.iter().rev() {
            if let JsonFrame::Object {
                pending_key: Some(key),
                ..
            } = frame
            {
                return key.as_str();
            }
        }
        ""
    }

    /// 显式栈主循环：零递归构建 [`ConfigValue`]，单遍检查深度与重复键。
    fn parse_iterative(&mut self) -> Result<ConfigValue, ConfigError> {
        let mut stack: Vec<JsonFrame> = Vec::new();

        loop {
            // 1. 解析当前期望位置的值；若遇到非空容器则压栈并进入下一轮读取子元素。
            let mut completed = match self.peek() {
                Some(b'[' | b'{') if stack.len() == self.max_depth => {
                    return Err(ConfigError::DepthLimitExceeded {
                        limit: self.max_depth,
                    });
                }
                Some(b'[') => {
                    self.rest = &self.rest[1..];
                    if self.take(b']') {
                        ConfigValue::Array(Vec::new())
                    } else {
                        stack.push(JsonFrame::Array { items: Vec::new() });
                        continue;
                    }
                }
                Some(b'{') => {
                    self.rest = &self.rest[1..];
                    if self.take(b'}') {
                        ConfigValue::Table(BTreeMap::new())
                    } else {
                        if self.peek() != Some(b'"') {
                            return Err(self.syntax_error());
                        }
                        let field: String = self.scalar()?;
                        if !self.take(b':') {
                            return Err(self.syntax_error());
                        }
                        stack.push(JsonFrame::Object {
                            table: BTreeMap::new(),
                            pending_key: Some(field),
                        });
                        continue;
                    }
                }
                Some(b'"') => self.scalar().map(ConfigValue::String)?,
                Some(b't' | b'f') => self.scalar().map(ConfigValue::Bool)?,
                Some(b'n') => self.scalar::<()>().map(|()| ConfigValue::Null)?,
                Some(b'-' | b'0'..=b'9') => {
                    let key = Self::nearest_key(&stack).to_owned();
                    self.number(&key)?
                }
                _ => return Err(self.syntax_error()),
            };

            // 2. 将已完成值向上归约回父容器，遇到逗号则准备读取下一个兄弟元素。
            loop {
                let Some(top) = stack.last_mut() else {
                    return Ok(completed);
                };
                match top {
                    JsonFrame::Array { items } => {
                        items.push(completed);
                        if self.take(b',') {
                            break;
                        }
                        if self.take(b']') {
                            let Some(JsonFrame::Array { items }) = stack.pop() else {
                                unreachable!("栈顶已确认为数组帧");
                            };
                            completed = ConfigValue::Array(items);
                            continue;
                        }
                        return Err(self.syntax_error());
                    }
                    JsonFrame::Object { table, pending_key } => {
                        let key = pending_key
                            .take()
                            .expect("归约对象字段值时必定存在待归属键名");
                        table.insert(key, completed);
                        if self.take(b',') {
                            if self.peek() != Some(b'"') {
                                return Err(self.syntax_error());
                            }
                            let next_key: String = self.scalar()?;
                            if table.contains_key(&next_key) {
                                return Err(ConfigError::DuplicateKey { key: next_key });
                            }
                            if !self.take(b':') {
                                return Err(self.syntax_error());
                            }
                            *pending_key = Some(next_key);
                            break;
                        }
                        if self.take(b'}') {
                            let Some(JsonFrame::Object { table, .. }) = stack.pop() else {
                                unreachable!("栈顶已确认为对象帧");
                            };
                            completed = ConfigValue::Table(table);
                            continue;
                        }
                        return Err(self.syntax_error());
                    }
                }
            }
        }
    }
}
