//! `ConfigValue` -> `serde::Deserializer`，供 INI 与 `.env` 有类型反序列化使用。
//!
//! 对字符串标量提供宽松解析（去首尾空白后调用目标类型标准库 `FromStr`，因此 `bool` 仅
//! 接受 `"true"` / `"false"`），并通过 `DepthBudgetDeserializer` 统一施加嵌套深度预算。

use std::{cell::Cell, collections::btree_map, fmt::Display, slice};

use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, EnumAccess, MapAccess, SeqAccess,
    VariantAccess, Visitor,
};

use crate::{
    depth::{DepthBudgetDeserializer, TypedErrorKind},
    error::ConfigError,
    value::ConfigValue,
};

impl de::Error for ConfigError {
    /// 丢弃底层可能包含配置值的消息文本，仅返回通用脱敏类型不匹配错误。
    fn custom<T: Display>(_msg: T) -> Self {
        ConfigError::TypeMismatch {
            key: String::new(),
            expected: "a compatible value",
        }
    }

    /// 缺失必填字段时保留字段名，不泄露配置值。
    fn missing_field(field: &'static str) -> Self {
        ConfigError::TypeMismatch {
            key: field.to_owned(),
            expected: "a present value",
        }
    }

    /// 出现未知字段时保留字段名。
    fn unknown_field(field: &str, _expected: &'static [&'static str]) -> Self {
        ConfigError::TypeMismatch {
            key: field.to_owned(),
            expected: "a known field",
        }
    }

    /// 检测到重复字段时映射为重复键错误。
    fn duplicate_field(field: &'static str) -> Self {
        ConfigError::DuplicateKey {
            key: field.to_owned(),
        }
    }
}

/// 将 [`ConfigValue`] 在深度预算保护下反序列化为目标类型 `T`。
pub(crate) fn deserialize<T: DeserializeOwned>(
    value: &ConfigValue,
    max_depth: usize,
) -> Result<T, ConfigError> {
    let side_error: Cell<Option<TypedErrorKind>> = Cell::new(None);
    let wrapped = DepthBudgetDeserializer::new(
        ValueDeserializer::root(value),
        max_depth,
        &side_error,
        false,
    );
    T::deserialize(wrapped).map_err(|error| match side_error.take() {
        Some(kind) => kind.into_config_error(),
        None => error,
    })
}

/// 把 [`ConfigValue`] 及其最近键名包装为 `serde::Deserializer`。
struct ValueDeserializer<'de> {
    /// 当前正在反序列化的配置值引用。
    value: &'de ConfigValue,
    /// 当前节点所属键名借用，根节点为空字符串。
    key: &'de str,
}

impl<'de> ValueDeserializer<'de> {
    /// 构造根配置值的反序列化器。
    fn root(value: &'de ConfigValue) -> Self {
        Self { value, key: "" }
    }

    /// 仅在失败路径分配键名构造类型不匹配错误。
    fn type_mismatch(&self, expected: &'static str) -> ConfigError {
        ConfigError::TypeMismatch {
            key: self.key.to_owned(),
            expected,
        }
    }
}

macro_rules! deserialize_lenient_int {
    ($method:ident, $visit:ident, $ty:ty, $label:literal) => {
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            match self.value {
                ConfigValue::Integer(value) => <$ty>::try_from(*value)
                    .map_err(|_| self.type_mismatch($label))
                    .and_then(|value| visitor.$visit(value)),
                ConfigValue::String(text) => text
                    .trim()
                    .parse::<$ty>()
                    .map_err(|_| self.type_mismatch($label))
                    .and_then(|value| visitor.$visit(value)),
                _ => Err(self.type_mismatch($label)),
            }
        }
    };
}

macro_rules! deserialize_lenient_float {
    ($method:ident, $visit:ident, $ty:ty, $label:literal) => {
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            match self.value {
                ConfigValue::Integer(value) => visitor.$visit(*value as $ty),
                ConfigValue::Float(value) => visitor.$visit(*value as $ty),
                ConfigValue::String(text) => text
                    .trim()
                    .parse::<$ty>()
                    .map_err(|_| self.type_mismatch($label))
                    .and_then(|value| visitor.$visit(value)),
                _ => Err(self.type_mismatch($label)),
            }
        }
    };
}

impl<'de> Deserializer<'de> for ValueDeserializer<'de> {
    type Error = ConfigError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.value {
            ConfigValue::Null => visitor.visit_unit(),
            ConfigValue::Bool(value) => visitor.visit_bool(*value),
            ConfigValue::Integer(value) => visitor.visit_i64(*value),
            ConfigValue::Float(value) => visitor.visit_f64(*value),
            ConfigValue::String(value) => visitor.visit_borrowed_str(value),
            ConfigValue::Array(items) => visitor.visit_seq(ValueSeqAccess {
                iter: items.iter(),
                key: self.key,
            }),
            ConfigValue::Table(table) => visitor.visit_map(ValueMapAccess {
                iter: table.iter(),
                pending: None,
            }),
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.value {
            ConfigValue::Bool(value) => visitor.visit_bool(*value),
            ConfigValue::String(text) => text
                .trim()
                .parse::<bool>()
                .map_err(|_| self.type_mismatch("bool"))
                .and_then(|value| visitor.visit_bool(value)),
            _ => Err(self.type_mismatch("bool")),
        }
    }

    deserialize_lenient_int!(deserialize_i8, visit_i8, i8, "i8");
    deserialize_lenient_int!(deserialize_i16, visit_i16, i16, "i16");
    deserialize_lenient_int!(deserialize_i32, visit_i32, i32, "i32");
    deserialize_lenient_int!(deserialize_i64, visit_i64, i64, "i64");
    deserialize_lenient_int!(deserialize_i128, visit_i128, i128, "i128");
    deserialize_lenient_int!(deserialize_u8, visit_u8, u8, "u8");
    deserialize_lenient_int!(deserialize_u16, visit_u16, u16, "u16");
    deserialize_lenient_int!(deserialize_u32, visit_u32, u32, "u32");
    deserialize_lenient_int!(deserialize_u64, visit_u64, u64, "u64");
    deserialize_lenient_int!(deserialize_u128, visit_u128, u128, "u128");
    deserialize_lenient_float!(deserialize_f32, visit_f32, f32, "f32");
    deserialize_lenient_float!(deserialize_f64, visit_f64, f64, "f64");

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.value {
            ConfigValue::String(text) => {
                let mut chars = text.chars();
                match (chars.next(), chars.next()) {
                    (Some(only), None) => visitor.visit_char(only),
                    _ => Err(self.type_mismatch("char")),
                }
            }
            _ => Err(self.type_mismatch("char")),
        }
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.value {
            ConfigValue::String(value) => visitor.visit_borrowed_str(value),
            _ => Err(self.type_mismatch("string")),
        }
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
        Err(self.type_mismatch("bytes"))
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.value {
            ConfigValue::Null => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.value {
            ConfigValue::Null => visitor.visit_unit(),
            _ => Err(self.type_mismatch("unit")),
        }
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.value {
            ConfigValue::Array(items) => visitor.visit_seq(ValueSeqAccess {
                iter: items.iter(),
                key: self.key,
            }),
            _ => Err(self.type_mismatch("array")),
        }
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.value {
            ConfigValue::Table(table) => visitor.visit_map(ValueMapAccess {
                iter: table.iter(),
                pending: None,
            }),
            _ => Err(self.type_mismatch("table")),
        }
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_map(visitor)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        match self.value {
            ConfigValue::String(variant) => visitor.visit_enum(StringEnumAccess { variant }),
            _ => Err(self.type_mismatch("enum")),
        }
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_any(visitor)
    }
}

/// 映射键与枚举变体名的轻量借用反序列化器。
struct KeyDeserializer<'de>(&'de str);

impl<'de> Deserializer<'de> for KeyDeserializer<'de> {
    type Error = ConfigError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_borrowed_str(self.0)
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_borrowed_str(self.0)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum ignored_any
    }
}

/// 配置数组元素的顺序反序列化访问器。
struct ValueSeqAccess<'de> {
    /// 数组元素迭代器。
    iter: slice::Iter<'de, ConfigValue>,
    /// 外层字段名借用。
    key: &'de str,
}

impl<'de> SeqAccess<'de> for ValueSeqAccess<'de> {
    type Error = ConfigError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        match self.iter.next() {
            Some(value) => seed
                .deserialize(ValueDeserializer {
                    value,
                    key: self.key,
                })
                .map(Some),
            None => Ok(None),
        }
    }
}

/// 配置表条目的键值对顺序反序列化访问器。
struct ValueMapAccess<'de> {
    /// 有序表条目迭代器。
    iter: btree_map::Iter<'de, String, ConfigValue>,
    /// 已读取键、待读取值的条目暂存。
    pending: Option<(&'de str, &'de ConfigValue)>,
}

impl<'de> MapAccess<'de> for ValueMapAccess<'de> {
    type Error = ConfigError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        match self.iter.next() {
            Some((key, value)) => {
                self.pending = Some((key.as_str(), value));
                seed.deserialize(KeyDeserializer(key.as_str())).map(Some)
            }
            None => Ok(None),
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        let Some((key, value)) = self.pending.take() else {
            return Err(ConfigError::TypeMismatch {
                key: String::new(),
                expected: "a map value after its key",
            });
        };
        seed.deserialize(ValueDeserializer { value, key })
    }
}

/// 字符串单元枚举反序列化访问器。
struct StringEnumAccess<'de> {
    /// 变体名称切片。
    variant: &'de str,
}

impl<'de> EnumAccess<'de> for StringEnumAccess<'de> {
    type Error = ConfigError;
    type Variant = UnitOnlyVariantAccess;

    fn variant_seed<S: DeserializeSeed<'de>>(
        self,
        seed: S,
    ) -> Result<(S::Value, Self::Variant), Self::Error> {
        let value = seed.deserialize(KeyDeserializer(self.variant))?;
        Ok((value, UnitOnlyVariantAccess))
    }
}

/// 仅接受单元变体的枚举访问器。
struct UnitOnlyVariantAccess;

impl<'de> VariantAccess<'de> for UnitOnlyVariantAccess {
    type Error = ConfigError;

    fn unit_variant(self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        _seed: T,
    ) -> Result<T::Value, Self::Error> {
        Err(ConfigError::TypeMismatch {
            key: String::new(),
            expected: "a unit enum variant",
        })
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        _len: usize,
        _visitor: V,
    ) -> Result<V::Value, Self::Error> {
        Err(ConfigError::TypeMismatch {
            key: String::new(),
            expected: "a unit enum variant",
        })
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, Self::Error> {
        Err(ConfigError::TypeMismatch {
            key: String::new(),
            expected: "a unit enum variant",
        })
    }
}
