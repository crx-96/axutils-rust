//! 配置文件解析后的无类型值树、显式栈安全析构与只读访问接口。

mod de;
mod merge;

use std::{collections::BTreeMap, mem};

#[cfg(feature = "yaml")]
pub(crate) use de::ConfigValueSeed;

/// 配置文件解析后的无类型值树。
///
/// `ConfigValue` 可能包含配置中的敏感字段（如密码或密钥），调用方不应将其整棵树原样写入
/// 日志或遥测系统。本类型实现显式栈 `Drop`，深层嵌套树析构时不会耗尽调用栈。
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ConfigValue {
    /// 空值（JSON / YAML 的 `null`）。
    Null,
    /// 布尔值。
    Bool(bool),
    /// 64 位有符号整数；解析阶段发现的超范围整数返回 [`crate::ConfigError::ValueOutOfRange`]。
    Integer(i64),
    /// 64 位浮点数。
    Float(f64),
    /// 字符串（TOML / YAML 日期时间标量也以字符串保留）。
    String(String),
    /// 数组。
    Array(Vec<ConfigValue>),
    /// 有序映射表（使用 [`BTreeMap`] 保证确定性键序并抵御哈希碰撞 DoS）。
    Table(BTreeMap<String, ConfigValue>),
}

impl Drop for ConfigValue {
    /// 以显式堆栈迭代释放嵌套子容器，防止极深配置树析构时触发递归栈溢出。
    fn drop(&mut self) {
        let mut stack = Vec::new();
        match self {
            Self::Array(items) => stack.append(items),
            Self::Table(table) => {
                let owned = mem::take(table);
                stack.extend(owned.into_values());
            }
            _ => return,
        }
        while let Some(mut node) = stack.pop() {
            match &mut node {
                Self::Array(items) => stack.append(items),
                Self::Table(table) => {
                    let owned = mem::take(table);
                    stack.extend(owned.into_values());
                }
                _ => {}
            }
        }
    }
}

impl ConfigValue {
    /// 按点号分隔路径逐层查找表字段（如 `"server.tls.port"`）；不支持数组下标或表达式。
    pub fn get(&self, path: &str) -> Option<&ConfigValue> {
        let mut current = self;
        for segment in path.split('.') {
            current = current.as_table()?.get(segment)?;
        }
        Some(current)
    }

    /// 返回值的稳定小写类型名：`"null"`、`"bool"`、`"integer"`、`"float"`、`"string"`、
    /// `"array"` 或 `"table"`。
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "bool",
            Self::Integer(_) => "integer",
            Self::Float(_) => "float",
            Self::String(_) => "string",
            Self::Array(_) => "array",
            Self::Table(_) => "table",
        }
    }

    /// 值为 [`Self::Bool`] 时返回内容，否则返回 `None`；不做隐式转换。
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// 值为 [`Self::Integer`] 时返回内容，否则返回 `None`；不做隐式转换。
    pub const fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Integer(value) => Some(*value),
            _ => None,
        }
    }

    /// 值为 [`Self::Float`] 时返回内容，否则返回 `None`；整数不会被隐式加宽。
    pub const fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(value) => Some(*value),
            _ => None,
        }
    }

    /// 值为 [`Self::String`] 时返回借用切片，否则返回 `None`。
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            _ => None,
        }
    }

    /// 值为 [`Self::Array`] 时返回只读切片，否则返回 `None`。
    pub fn as_array(&self) -> Option<&[ConfigValue]> {
        match self {
            Self::Array(value) => Some(value),
            _ => None,
        }
    }

    /// 值为 [`Self::Table`] 时返回有序表引用，否则返回 `None`。
    pub fn as_table(&self) -> Option<&BTreeMap<String, ConfigValue>> {
        match self {
            Self::Table(value) => Some(value),
            _ => None,
        }
    }
}
