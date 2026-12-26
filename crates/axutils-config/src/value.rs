//! 配置文件解析后的无类型值树、显式栈安全析构与只读访问接口。

use std::{cell::Cell, collections::BTreeMap, fmt};

use serde::{
    Deserialize,
    de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor},
};

use crate::depth::{TypedErrorKind, record_side_error};

/// 通过标准 `serde::Deserialize` 入口构建 [`ConfigValue`] 时的深度安全网。
const MAX_DEPTH_CEILING: usize = 256;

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
                let owned = std::mem::take(table);
                stack.extend(owned.into_values());
            }
            _ => return,
        }
        while let Some(mut node) = stack.pop() {
            match &mut node {
                Self::Array(items) => stack.append(items),
                Self::Table(table) => {
                    let owned = std::mem::take(table);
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

/// 携带深度预算与栈上 [`Cell`] 旁路槽的无类型值树反序列化种子（供 YAML 后端复用）。
#[cfg(feature = "yaml")]
pub(crate) struct ConfigValueSeed<'a> {
    /// 当前允许进入的剩余容器深度。
    remaining_depth: usize,
    /// 加载器原始深度上限。
    limit: usize,
    /// 最近一层表字段名（数组元素共享，根节点为空）。
    key: &'a str,
    /// 栈上结构化错误旁路槽。
    side_error: &'a Cell<Option<TypedErrorKind>>,
}

#[cfg(feature = "yaml")]
impl<'a> ConfigValueSeed<'a> {
    /// 构造带深度上限和错误旁路槽的根反序列化种子。
    pub(crate) fn new(max_depth: usize, side_error: &'a Cell<Option<TypedErrorKind>>) -> Self {
        Self {
            remaining_depth: max_depth,
            limit: max_depth,
            key: "",
            side_error,
        }
    }
}

#[cfg(feature = "yaml")]
impl<'de> DeserializeSeed<'de> for ConfigValueSeed<'_> {
    type Value = ConfigValue;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(ConfigValueVisitor {
            remaining_depth: self.remaining_depth,
            limit: self.limit,
            key: self.key,
            side_error: Some(self.side_error),
        })
    }
}

impl<'de> Deserialize<'de> for ConfigValue {
    /// 标准 `serde::Deserialize` 入口，默认施加 [`crate::MAX_MAX_DEPTH`]（256）深度安全网。
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ConfigValueVisitor {
            remaining_depth: MAX_DEPTH_CEILING,
            limit: MAX_DEPTH_CEILING,
            key: "",
            side_error: None,
        })
    }
}

/// 通用 [`ConfigValue`] serde 访客；存在 `side_error` 时写入结构化旁路槽，无 NUL 哨兵。
struct ConfigValueVisitor<'a> {
    /// 剩余容器深度预算。
    remaining_depth: usize,
    /// 原始深度上限。
    limit: usize,
    /// 最近的表字段名。
    key: &'a str,
    /// 可选结构化错误旁路槽。
    side_error: Option<&'a Cell<Option<TypedErrorKind>>>,
}

impl ConfigValueVisitor<'_> {
    /// 触发深度超限错误并写入旁路槽（若有）。
    fn depth_error<E: de::Error>(&self) -> E {
        if let Some(slot) = self.side_error {
            record_side_error(
                slot,
                TypedErrorKind::DepthLimitExceeded { limit: self.limit },
            );
        }
        E::custom("depth limit exceeded")
    }

    /// 触发重复键错误并写入旁路槽（若有）。
    fn duplicate_key_error<E: de::Error>(&self, key: String) -> E {
        if let Some(slot) = self.side_error {
            record_side_error(slot, TypedErrorKind::DuplicateKey { key });
        }
        E::custom("duplicate key")
    }

    /// 触发整数越界错误并写入旁路槽（若有）。
    fn out_of_range_error<E: de::Error>(&self) -> E {
        #[cfg(feature = "yaml")]
        if let Some(slot) = self.side_error {
            record_side_error(
                slot,
                TypedErrorKind::ValueOutOfRange {
                    key: self.key.to_owned(),
                },
            );
        }
        #[cfg(not(feature = "yaml"))]
        let _ = self.key;
        E::custom("integer value out of range")
    }
}

impl<'de> Visitor<'de> for ConfigValueVisitor<'_> {
    type Value = ConfigValue;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a configuration value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(ConfigValue::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(ConfigValue::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
        Ok(ConfigValue::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        Ok(ConfigValue::Integer(value))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        i64::try_from(value)
            .map(ConfigValue::Integer)
            .map_err(|_| self.out_of_range_error())
    }

    fn visit_i128<E: de::Error>(self, value: i128) -> Result<Self::Value, E> {
        i64::try_from(value)
            .map(ConfigValue::Integer)
            .map_err(|_| self.out_of_range_error())
    }

    fn visit_u128<E: de::Error>(self, value: u128) -> Result<Self::Value, E> {
        i64::try_from(value)
            .map(ConfigValue::Integer)
            .map_err(|_| self.out_of_range_error())
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
        Ok(ConfigValue::Float(value))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(ConfigValue::String(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
        Ok(ConfigValue::String(value))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let Some(remaining_depth) = self.remaining_depth.checked_sub(1) else {
            return Err(self.depth_error());
        };
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(ConfigValueVisitorSeed {
            remaining_depth,
            limit: self.limit,
            key: self.key,
            side_error: self.side_error,
        })? {
            items.push(item);
        }
        Ok(ConfigValue::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let Some(remaining_depth) = self.remaining_depth.checked_sub(1) else {
            return Err(self.depth_error());
        };
        let mut table = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            if table.contains_key(&key) {
                return Err(self.duplicate_key_error(key));
            }
            let value = map.next_value_seed(ConfigValueVisitorSeed {
                remaining_depth,
                limit: self.limit,
                key: &key,
                side_error: self.side_error,
            })?;
            table.insert(key, value);
        }
        Ok(ConfigValue::Table(table))
    }
}

/// 内部递归子节点使用的种子包装器，透传同一 `side_error` 槽与字段名。
struct ConfigValueVisitorSeed<'a> {
    /// 剩余深度预算。
    remaining_depth: usize,
    /// 原始深度上限。
    limit: usize,
    /// 最近表字段名。
    key: &'a str,
    /// 可选结构化错误旁路槽。
    side_error: Option<&'a Cell<Option<TypedErrorKind>>>,
}

impl<'de> DeserializeSeed<'de> for ConfigValueVisitorSeed<'_> {
    type Value = ConfigValue;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(ConfigValueVisitor {
            remaining_depth: self.remaining_depth,
            limit: self.limit,
            key: self.key,
            side_error: self.side_error,
        })
    }
}
