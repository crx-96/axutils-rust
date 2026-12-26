//! `rust-ini` 后端：INI 文本到 [`ConfigValue`] 及经 [`crate::de`] 的有类型读取。

use std::collections::BTreeMap;

use ini::{Ini, ParseError, ParseOption};
use serde::de::DeserializeOwned;

use crate::{de, error::ConfigError, value::ConfigValue};

/// 显式固定 `rust-ini` 解析选项，避免受上游默认值变化影响。
fn parse_options() -> ParseOption {
    ParseOption {
        enabled_quote: true,
        enabled_escape: true,
        enabled_indented_mutiline_value: false,
        enabled_preserve_key_leading_whitespace: false,
    }
}

/// 将 `rust-ini` 的 section 名称统一转换为 `String`（兼容其可选大小写不敏感特性）。
#[inline]
fn into_section_name(name: impl Into<String>) -> String {
    name.into()
}

/// 将 INI 文本解析为 [`ConfigValue`]，在深度预算内拒绝同级重复键与重复 section。
pub(crate) fn parse_value(text: &str, max_depth: usize) -> Result<ConfigValue, ConfigError> {
    let document = Ini::load_from_str_opt(text, parse_options()).map_err(map_parse_error)?;

    let mut root: BTreeMap<String, ConfigValue> = BTreeMap::new();
    for (section_name, properties) in document {
        match section_name.map(into_section_name) {
            None => {
                // 通用 section 的键直接挂入顶层表。
                for (key, value) in properties {
                    if root.contains_key(&key) {
                        return Err(ConfigError::DuplicateKey { key });
                    }
                    root.insert(key, ConfigValue::String(value));
                }
            }
            Some(name) => {
                if max_depth < 2 {
                    return Err(ConfigError::DepthLimitExceeded { limit: max_depth });
                }
                let mut table: BTreeMap<String, ConfigValue> = BTreeMap::new();
                for (key, value) in properties {
                    if table.contains_key(&key) {
                        return Err(ConfigError::DuplicateKey { key });
                    }
                    table.insert(key, ConfigValue::String(value));
                }
                if root.contains_key(&name) {
                    return Err(ConfigError::DuplicateKey { key: name });
                }
                root.insert(name, ConfigValue::Table(table));
            }
        }
    }

    Ok(ConfigValue::Table(root))
}

/// 解析 INI 文本并通过宽松标量反序列化器转换为调用方类型 `T`。
pub(crate) fn parse<T: DeserializeOwned>(text: &str, max_depth: usize) -> Result<T, ConfigError> {
    let value = parse_value(text, max_depth)?;
    de::deserialize(&value, max_depth)
}

/// 仅提取行列号构造脱敏的 INI 解析错误。
fn map_parse_error(error: ParseError) -> ConfigError {
    ConfigError::Parse {
        format: "ini",
        line: Some(error.line),
        column: Some(error.col),
    }
}
