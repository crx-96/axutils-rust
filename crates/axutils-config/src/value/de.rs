//! [`ConfigValue`] 受深度预算与结构化错误旁路保护的 `serde` 反序列化实现。

use std::{cell::Cell, collections::BTreeMap, fmt};

use serde::{
    Deserialize,
    de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor},
};

use crate::depth::{TypedErrorKind, record_side_error};

use super::ConfigValue;

/// 通过标准 `serde::Deserialize` 入口构建 [`ConfigValue`] 时的深度安全网。
const MAX_DEPTH_CEILING: usize = 256;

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
