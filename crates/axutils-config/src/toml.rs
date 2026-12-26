//! `toml` 后端：显式栈无类型值树构建与 `DepthBudgetDeserializer` 有类型反序列化。

use std::{borrow::Cow, cell::Cell, collections::BTreeMap, vec::IntoIter};

use serde::de::DeserializeOwned;
use toml::{
    Spanned,
    de::{
        DeFloat, DeInteger, DeTable, DeValue, Deserializer as TomlDeserializer, Error as TomlError,
    },
};

use crate::{
    depth::{DepthBudgetDeserializer, TypedErrorKind},
    error::{ConfigError, line_column_at},
    value::ConfigValue,
};

/// 显式栈帧：替代相互递归函数，以迭代方式将 TOML AST 转换为 [`ConfigValue`]。
enum TomlFrame<'a> {
    /// 正在迭代转换的 TOML 数组。
    Array {
        /// 尚未转换的剩余数组元素迭代器。
        iter: IntoIter<Spanned<DeValue<'a>>>,
        /// 已转换完成的元素列表。
        items: Vec<ConfigValue>,
        /// 外层最近的表字段名（用于整数越界诊断）。
        key: String,
    },
    /// 正在迭代转换的 TOML 表。
    Table {
        /// 尚未转换的剩余键值对迭代器。
        iter: IntoIter<(Spanned<Cow<'a, str>>, Spanned<DeValue<'a>>)>,
        /// 已转换完成的有序表。
        table: BTreeMap<String, ConfigValue>,
        /// 当前正在转换值的字段名。
        pending_key: Option<String>,
    },
}

/// 先经后端校验完整 TOML 语法，再以显式栈迭代转换无类型 [`ConfigValue`] 并施加深度上限。
pub(crate) fn parse_value(text: &str, max_depth: usize) -> Result<ConfigValue, ConfigError> {
    let root = DeTable::parse(text).map_err(|error| map_parse_error(text, &error, max_depth))?;
    convert_table_iterative(root.into_inner(), text, max_depth)
}

/// 通过 [`DepthBudgetDeserializer`] 在深度预算保护下执行有类型 TOML 反序列化。
pub(crate) fn parse<T: DeserializeOwned>(text: &str, max_depth: usize) -> Result<T, ConfigError> {
    let side_error: Cell<Option<TypedErrorKind>> = Cell::new(None);
    let deserializer =
        TomlDeserializer::parse(text).map_err(|error| map_parse_error(text, &error, max_depth))?;
    let wrapped = DepthBudgetDeserializer::new(deserializer, max_depth, &side_error, false);
    T::deserialize(wrapped).map_err(|error| match side_error.take() {
        Some(kind) => kind.into_config_error(),
        None => map_parse_error(text, &error, max_depth),
    })
}

/// 使用显式栈将已解析的 `DeTable` 迭代转换为 [`ConfigValue`]，零函数递归。
fn convert_table_iterative(
    root: DeTable<'_>,
    text: &str,
    max_depth: usize,
) -> Result<ConfigValue, ConfigError> {
    if max_depth == 0 {
        return Err(ConfigError::DepthLimitExceeded { limit: max_depth });
    }

    let entries: Vec<_> = root.into_iter().collect();
    let mut stack = vec![TomlFrame::Table {
        iter: entries.into_iter(),
        table: BTreeMap::new(),
        pending_key: None,
    }];

    loop {
        // 1. 从栈顶帧取出下一个待转换子值；若当前帧已遍历完毕，则弹出并向上归约。
        let next_item = match stack.last_mut().expect("显式栈在返回根值前非空") {
            TomlFrame::Table {
                iter, pending_key, ..
            } => {
                if let Some((key, value)) = iter.next() {
                    let key_str = key.into_inner().into_owned();
                    *pending_key = Some(key_str.clone());
                    Some((key_str, value))
                } else {
                    None
                }
            }
            TomlFrame::Array { iter, key, .. } => iter.next().map(|value| (key.clone(), value)),
        };

        let completed = match next_item {
            Some((key, spanned)) => {
                let offset = spanned.span().start;
                match spanned.into_inner() {
                    DeValue::String(value) => ConfigValue::String(value.into_owned()),
                    DeValue::Boolean(value) => ConfigValue::Bool(value),
                    DeValue::Datetime(value) => ConfigValue::String(value.to_string()),
                    DeValue::Integer(value) => convert_integer(&value, text, offset, &key)?,
                    DeValue::Float(value) => convert_float(&value, text, offset)?,
                    DeValue::Array(values) => {
                        if stack.len() == max_depth {
                            return Err(ConfigError::DepthLimitExceeded { limit: max_depth });
                        }
                        let items = Vec::with_capacity(values.len());
                        stack.push(TomlFrame::Array {
                            iter: values.into_iter(),
                            items,
                            key,
                        });
                        continue;
                    }
                    DeValue::Table(table) => {
                        if stack.len() == max_depth {
                            return Err(ConfigError::DepthLimitExceeded { limit: max_depth });
                        }
                        let entries: Vec<_> = table.into_iter().collect();
                        stack.push(TomlFrame::Table {
                            iter: entries.into_iter(),
                            table: BTreeMap::new(),
                            pending_key: None,
                        });
                        continue;
                    }
                }
            }
            None => match stack.pop().expect("栈顶帧存在") {
                TomlFrame::Array { items, .. } => ConfigValue::Array(items),
                TomlFrame::Table { table, .. } => ConfigValue::Table(table),
            },
        };

        // 2. 将转换完成的标量或子容器写入父帧；若栈已清空则直接返回根值。
        let Some(parent) = stack.last_mut() else {
            return Ok(completed);
        };
        match parent {
            TomlFrame::Array { items, .. } => {
                items.push(completed);
            }
            TomlFrame::Table {
                table, pending_key, ..
            } => {
                let key = pending_key
                    .take()
                    .expect("归约表字段值时必定存在待归属键名");
                table.insert(key, completed);
            }
        }
    }
}

/// 转换 TOML 整数节点，保留 `i64` 范围错误与超出 `i128`/`u128` 的解析错误分类。
fn convert_integer(
    value: &DeInteger<'_>,
    text: &str,
    offset: usize,
    key: &str,
) -> Result<ConfigValue, ConfigError> {
    let raw = value.as_str();
    let radix = value.radix();
    if let Ok(parsed) = i64::from_str_radix(raw, radix) {
        return Ok(ConfigValue::Integer(parsed));
    }
    if i128::from_str_radix(raw, radix).is_ok() || u128::from_str_radix(raw, radix).is_ok() {
        return Err(ConfigError::ValueOutOfRange {
            key: key.to_owned(),
        });
    }
    Err(parse_error_at(text, offset))
}

/// 转换 TOML 浮点节点，保留显式 `inf`/`nan` 并拒绝普通数值指数溢出。
fn convert_float(
    value: &DeFloat<'_>,
    text: &str,
    offset: usize,
) -> Result<ConfigValue, ConfigError> {
    let raw = value.as_str();
    match raw.parse::<f64>() {
        Ok(parsed) if !parsed.is_infinite() || raw.contains("inf") => {
            Ok(ConfigValue::Float(parsed))
        }
        _ => Err(parse_error_at(text, offset)),
    }
}

/// 将 `toml::de::Error` 映射为脱敏 [`ConfigError`]，兼容捕获底层解析器的递归上限错误。
fn map_parse_error(text: &str, error: &TomlError, max_depth: usize) -> ConfigError {
    // 面对极深恶意嵌套（如 512 层），toml 词法/AST 阶段可能先触发自身递归上限保护。
    let msg = error.message();
    if msg.contains("recursion depth") || msg.contains("recursion limit") {
        return ConfigError::DepthLimitExceeded { limit: max_depth };
    }
    let (line, column) = match error.span() {
        Some(span) => {
            let (line, column) = line_column_at(text, span.start);
            (Some(line), Some(column))
        }
        None => (None, None),
    };
    ConfigError::Parse {
        format: "toml",
        line,
        column,
    }
}

/// 按节点起始字节偏移构造脱敏的 TOML 解析错误。
fn parse_error_at(text: &str, byte_offset: usize) -> ConfigError {
    let (line, column) = line_column_at(text, byte_offset);
    ConfigError::Parse {
        format: "toml",
        line: Some(line),
        column: Some(column),
    }
}
