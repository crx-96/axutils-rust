//! 单遍有类型反序列化阶段的映射重复键拦截器。

use std::{cell::Cell, collections::BTreeSet, fmt};

use serde::de::{self, DeserializeSeed, Deserializer, EnumAccess, Visitor};

use super::{TypedErrorKind, record_side_error};

/// 拦截映射键反序列化以在单遍解析中同步检测重复键的种子包装器。
pub(super) struct DuplicateKeyCheckSeed<'a, 'k, S> {
    /// 被包装的键反序列化种子。
    pub(super) inner: S,
    /// 当前映射作用域的已见键集合。
    pub(super) seen_keys: &'k mut BTreeSet<String>,
    /// 结构化错误旁路槽。
    pub(super) side_error: &'a Cell<Option<TypedErrorKind>>,
}

impl<'de, 'a, 'k, S> DeserializeSeed<'de> for DuplicateKeyCheckSeed<'a, 'k, S>
where
    S: DeserializeSeed<'de>,
{
    type Value = S::Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.inner.deserialize(DuplicateKeyDeserializer {
            inner: deserializer,
            seen_keys: self.seen_keys,
            side_error: self.side_error,
        })
    }
}

/// 捕获映射键并查重后透明转发给调用方键访客的反序列化器包装。
struct DuplicateKeyDeserializer<'a, 'k, D> {
    /// 底层键反序列化器。
    inner: D,
    /// 当前映射作用域的已见键集合。
    seen_keys: &'k mut BTreeSet<String>,
    /// 结构化错误旁路槽。
    side_error: &'a Cell<Option<TypedErrorKind>>,
}

impl<'a, 'k, D> DuplicateKeyDeserializer<'a, 'k, D> {
    /// 构造携带当前映射查重集合的访客包装。
    fn wrap_visitor<V>(self, visitor: V) -> (D, DuplicateKeyVisitor<'a, 'k, V>) {
        (
            self.inner,
            DuplicateKeyVisitor {
                inner: visitor,
                seen_keys: self.seen_keys,
                side_error: self.side_error,
            },
        )
    }
}

macro_rules! forward_dup_key_method {
    ($method:ident) => {
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            let (inner, wrapped) = self.wrap_visitor(visitor);
            inner.$method(wrapped)
        }
    };
}

impl<'de, 'a, 'k, D> Deserializer<'de> for DuplicateKeyDeserializer<'a, 'k, D>
where
    D: Deserializer<'de>,
{
    type Error = D::Error;

    forward_dup_key_method!(deserialize_any);
    forward_dup_key_method!(deserialize_bool);
    forward_dup_key_method!(deserialize_i8);
    forward_dup_key_method!(deserialize_i16);
    forward_dup_key_method!(deserialize_i32);
    forward_dup_key_method!(deserialize_i64);
    forward_dup_key_method!(deserialize_i128);
    forward_dup_key_method!(deserialize_u8);
    forward_dup_key_method!(deserialize_u16);
    forward_dup_key_method!(deserialize_u32);
    forward_dup_key_method!(deserialize_u64);
    forward_dup_key_method!(deserialize_u128);
    forward_dup_key_method!(deserialize_f32);
    forward_dup_key_method!(deserialize_f64);
    forward_dup_key_method!(deserialize_char);
    forward_dup_key_method!(deserialize_str);
    forward_dup_key_method!(deserialize_string);
    forward_dup_key_method!(deserialize_option);
    forward_dup_key_method!(deserialize_identifier);

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let (inner, wrapped) = self.wrap_visitor(visitor);
        inner.deserialize_newtype_struct(name, wrapped)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let (inner, wrapped) = self.wrap_visitor(visitor);
        inner.deserialize_enum(name, variants, wrapped)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let (inner, wrapped) = self.wrap_visitor(visitor);
        inner.deserialize_any(wrapped)
    }

    serde::forward_to_deserialize_any! {
        bytes byte_buf unit unit_struct seq tuple tuple_struct map struct
    }
}

/// 在键到达调用方访客前登记查重的拦截访客，兼容字符串、数值、布尔、字符、newtype 与枚举键。
struct DuplicateKeyVisitor<'a, 'k, V> {
    /// 被包装的调用方键访客。
    inner: V,
    /// 当前映射作用域的已见键集合。
    seen_keys: &'k mut BTreeSet<String>,
    /// 结构化错误旁路槽。
    side_error: &'a Cell<Option<TypedErrorKind>>,
}

impl<'a, 'k, V> DuplicateKeyVisitor<'a, 'k, V> {
    /// 登记键名；若已存在则向旁路槽写入 [`TypedErrorKind::DuplicateKey`] 并返回错误。
    fn record_key<E: de::Error>(&mut self, key: &str) -> Result<(), E> {
        if self.seen_keys.contains(key) {
            record_side_error(
                self.side_error,
                TypedErrorKind::DuplicateKey {
                    key: key.to_owned(),
                },
            );
            return Err(de::Error::custom("duplicate key"));
        }
        self.seen_keys.insert(key.to_owned());
        Ok(())
    }
}

macro_rules! visit_dup_key_display {
    ($method:ident, $ty:ty) => {
        fn $method<E: de::Error>(mut self, v: $ty) -> Result<Self::Value, E> {
            self.record_key(&v.to_string())?;
            self.inner.$method(v)
        }
    };
}

impl<'de, 'a, 'k, V> Visitor<'de> for DuplicateKeyVisitor<'a, 'k, V>
where
    V: Visitor<'de>,
{
    type Value = V::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.expecting(formatter)
    }

    visit_dup_key_display!(visit_bool, bool);
    visit_dup_key_display!(visit_i8, i8);
    visit_dup_key_display!(visit_i16, i16);
    visit_dup_key_display!(visit_i32, i32);
    visit_dup_key_display!(visit_i64, i64);
    visit_dup_key_display!(visit_i128, i128);
    visit_dup_key_display!(visit_u8, u8);
    visit_dup_key_display!(visit_u16, u16);
    visit_dup_key_display!(visit_u32, u32);
    visit_dup_key_display!(visit_u64, u64);
    visit_dup_key_display!(visit_u128, u128);
    visit_dup_key_display!(visit_f32, f32);
    visit_dup_key_display!(visit_f64, f64);
    visit_dup_key_display!(visit_char, char);

    fn visit_str<E: de::Error>(mut self, v: &str) -> Result<Self::Value, E> {
        self.record_key(v)?;
        self.inner.visit_str(v)
    }

    fn visit_borrowed_str<E: de::Error>(mut self, v: &'de str) -> Result<Self::Value, E> {
        self.record_key(v)?;
        self.inner.visit_borrowed_str(v)
    }

    fn visit_string<E: de::Error>(mut self, v: String) -> Result<Self::Value, E> {
        self.record_key(&v)?;
        self.inner.visit_string(v)
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        self.inner.visit_none()
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.inner.visit_some(DuplicateKeyDeserializer {
            inner: deserializer,
            seen_keys: self.seen_keys,
            side_error: self.side_error,
        })
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        self.inner.visit_newtype_struct(DuplicateKeyDeserializer {
            inner: deserializer,
            seen_keys: self.seen_keys,
            side_error: self.side_error,
        })
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        self.inner.visit_enum(DuplicateKeyEnumAccess {
            inner: data,
            seen_keys: self.seen_keys,
            side_error: self.side_error,
        })
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        self.inner.visit_unit()
    }
}

/// 拦截枚举类型映射键的变体名称以完成重复键检测的访问器包装。
struct DuplicateKeyEnumAccess<'a, 'k, A> {
    /// 底层枚举访问器。
    inner: A,
    /// 当前映射作用域的已见键集合。
    seen_keys: &'k mut BTreeSet<String>,
    /// 结构化错误旁路槽。
    side_error: &'a Cell<Option<TypedErrorKind>>,
}

impl<'de, 'a, 'k, A> EnumAccess<'de> for DuplicateKeyEnumAccess<'a, 'k, A>
where
    A: EnumAccess<'de>,
{
    type Error = A::Error;
    type Variant = A::Variant;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        self.inner.variant_seed(DuplicateKeyCheckSeed {
            inner: seed,
            seen_keys: self.seen_keys,
            side_error: self.side_error,
        })
    }
}
