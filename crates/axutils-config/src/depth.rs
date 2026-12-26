//! 有类型反序列化的深度预算包装器与 `&Cell` 结构化错误旁路通道。
//!
//! 彻底取代脆弱的 `\0axutils:config:` NUL 字符串哨兵：深度超限、重复键与整数越界直接
//! 写入栈上的 [`Cell<Option<TypedErrorKind>>`]，上游后端仅收到脱敏的占位错误消息。

use std::{cell::Cell, collections::BTreeSet, fmt};

use serde::de::{
    self, DeserializeSeed, Deserializer, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor,
};

use crate::error::ConfigError;

/// 通过栈上 [`Cell`] 旁路传递的结构化反序列化错误分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TypedErrorKind {
    /// 容器嵌套深度超出加载器配置上限。
    DepthLimitExceeded {
        /// 生效的深度上限。
        limit: usize,
    },
    /// 同一映射作用域内检测到重复键。
    DuplicateKey {
        /// 重复的键名。
        key: String,
    },
    /// 无类型整数超出 `i64` 表示范围。
    #[cfg(feature = "yaml")]
    ValueOutOfRange {
        /// 触发越界的键名（顶层标量时为空字符串）。
        key: String,
    },
}

impl TypedErrorKind {
    /// 将旁路错误分类直接转换为对外 [`ConfigError`]。
    pub(crate) fn into_config_error(self) -> ConfigError {
        match self {
            Self::DepthLimitExceeded { limit } => ConfigError::DepthLimitExceeded { limit },
            Self::DuplicateKey { key } => ConfigError::DuplicateKey { key },
            #[cfg(feature = "yaml")]
            Self::ValueOutOfRange { key } => ConfigError::ValueOutOfRange { key },
        }
    }
}

/// 若错误旁路槽尚空，则记录首个结构化错误（保留最先触发的根因）。
pub(crate) fn record_side_error(slot: &Cell<Option<TypedErrorKind>>, kind: TypedErrorKind) {
    let existing = slot.take();
    if existing.is_some() {
        slot.set(existing);
    } else {
        slot.set(Some(kind));
    }
}

/// 为任意 [`serde::Deserializer`] 施加容器嵌套深度预算（并可选执行单遍重复键拦截）的包装器。
pub(crate) struct DepthBudgetDeserializer<'a, D> {
    /// 底层格式反序列化器。
    inner: D,
    /// 当前节点剩余允许进入的容器层数；标量不消耗预算。
    remaining_depth: usize,
    /// 加载器配置的原始深度上限，用于构造精确错误诊断。
    limit: usize,
    /// 栈上结构化错误旁路槽。
    side_error: &'a Cell<Option<TypedErrorKind>>,
    /// 是否在每个映射作用域中同步检测重复键（JSON 单遍模式启用）。
    reject_duplicate_keys: bool,
}

impl<'a, D> DepthBudgetDeserializer<'a, D> {
    /// 创建带深度预算与可选重复键校验的反序列化器包装。
    pub(crate) fn new(
        inner: D,
        max_depth: usize,
        side_error: &'a Cell<Option<TypedErrorKind>>,
        reject_duplicate_keys: bool,
    ) -> Self {
        Self {
            inner,
            remaining_depth: max_depth,
            limit: max_depth,
            side_error,
            reject_duplicate_keys,
        }
    }

    /// 构造携带当前剩余预算的访客包装器。
    fn wrap_visitor<V>(&self, visitor: V) -> DepthBudgetVisitor<'a, V> {
        DepthBudgetVisitor {
            inner: visitor,
            remaining_depth: self.remaining_depth,
            limit: self.limit,
            side_error: self.side_error,
            reject_duplicate_keys: self.reject_duplicate_keys,
        }
    }
}

macro_rules! forward_scalar_method {
    ($method:ident) => {
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            self.inner.$method(visitor)
        }
    };
}

impl<'de, 'a, D> Deserializer<'de> for DepthBudgetDeserializer<'a, D>
where
    D: Deserializer<'de>,
{
    type Error = D::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_any(wrapped)
    }

    forward_scalar_method!(deserialize_bool);
    forward_scalar_method!(deserialize_i8);
    forward_scalar_method!(deserialize_i16);
    forward_scalar_method!(deserialize_i32);
    forward_scalar_method!(deserialize_i64);
    forward_scalar_method!(deserialize_i128);
    forward_scalar_method!(deserialize_u8);
    forward_scalar_method!(deserialize_u16);
    forward_scalar_method!(deserialize_u32);
    forward_scalar_method!(deserialize_u64);
    forward_scalar_method!(deserialize_u128);
    forward_scalar_method!(deserialize_f32);
    forward_scalar_method!(deserialize_f64);
    forward_scalar_method!(deserialize_char);
    forward_scalar_method!(deserialize_str);
    forward_scalar_method!(deserialize_string);
    forward_scalar_method!(deserialize_bytes);
    forward_scalar_method!(deserialize_byte_buf);
    forward_scalar_method!(deserialize_unit);
    forward_scalar_method!(deserialize_identifier);

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_option(wrapped)
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_unit_struct(name, visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_newtype_struct(name, wrapped)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_seq(wrapped)
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_tuple(len, wrapped)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_tuple_struct(name, len, wrapped)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_map(wrapped)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_struct(name, fields, wrapped)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_enum(name, variants, wrapped)
    }

    /// 被目标结构体忽略的未知字段也必须受深度与重复键预算监控，防止经由未知字段绕过保护。
    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_any(wrapped)
    }

    fn is_human_readable(&self) -> bool {
        self.inner.is_human_readable()
    }
}

/// 拦截容器入口（数组/映射/枚举/newtype/option）并向下传递剩余深度预算的访客包装器。
struct DepthBudgetVisitor<'a, V> {
    /// 被包装的调用方访客。
    inner: V,
    /// 当前节点剩余允许的容器深度。
    remaining_depth: usize,
    /// 原始深度上限。
    limit: usize,
    /// 结构化错误旁路槽。
    side_error: &'a Cell<Option<TypedErrorKind>>,
    /// 是否拒绝映射内重复键。
    reject_duplicate_keys: bool,
}

impl<'de, 'a, V> Visitor<'de> for DepthBudgetVisitor<'a, V>
where
    V: Visitor<'de>,
{
    type Value = V::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.expecting(formatter)
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        self.inner.visit_bool(v)
    }

    fn visit_i8<E: de::Error>(self, v: i8) -> Result<Self::Value, E> {
        self.inner.visit_i8(v)
    }

    fn visit_i16<E: de::Error>(self, v: i16) -> Result<Self::Value, E> {
        self.inner.visit_i16(v)
    }

    fn visit_i32<E: de::Error>(self, v: i32) -> Result<Self::Value, E> {
        self.inner.visit_i32(v)
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        self.inner.visit_i64(v)
    }

    fn visit_i128<E: de::Error>(self, v: i128) -> Result<Self::Value, E> {
        self.inner.visit_i128(v)
    }

    fn visit_u8<E: de::Error>(self, v: u8) -> Result<Self::Value, E> {
        self.inner.visit_u8(v)
    }

    fn visit_u16<E: de::Error>(self, v: u16) -> Result<Self::Value, E> {
        self.inner.visit_u16(v)
    }

    fn visit_u32<E: de::Error>(self, v: u32) -> Result<Self::Value, E> {
        self.inner.visit_u32(v)
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        self.inner.visit_u64(v)
    }

    fn visit_u128<E: de::Error>(self, v: u128) -> Result<Self::Value, E> {
        self.inner.visit_u128(v)
    }

    fn visit_f32<E: de::Error>(self, v: f32) -> Result<Self::Value, E> {
        self.inner.visit_f32(v)
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        self.inner.visit_f64(v)
    }

    fn visit_char<E: de::Error>(self, v: char) -> Result<Self::Value, E> {
        self.inner.visit_char(v)
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        self.inner.visit_str(v)
    }

    fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
        self.inner.visit_borrowed_str(v)
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        self.inner.visit_string(v)
    }

    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
        self.inner.visit_bytes(v)
    }

    fn visit_borrowed_bytes<E: de::Error>(self, v: &'de [u8]) -> Result<Self::Value, E> {
        self.inner.visit_borrowed_bytes(v)
    }

    fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> {
        self.inner.visit_byte_buf(v)
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        self.inner.visit_none()
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.inner.visit_some(DepthBudgetDeserializer {
            inner: deserializer,
            remaining_depth: self.remaining_depth,
            limit: self.limit,
            side_error: self.side_error,
            reject_duplicate_keys: self.reject_duplicate_keys,
        })
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        self.inner.visit_unit()
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        self.inner.visit_newtype_struct(DepthBudgetDeserializer {
            inner: deserializer,
            remaining_depth: self.remaining_depth,
            limit: self.limit,
            side_error: self.side_error,
            reject_duplicate_keys: self.reject_duplicate_keys,
        })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        let Some(child_depth) = self.remaining_depth.checked_sub(1) else {
            record_side_error(
                self.side_error,
                TypedErrorKind::DepthLimitExceeded { limit: self.limit },
            );
            return Err(de::Error::custom("depth limit exceeded"));
        };
        self.inner.visit_seq(DepthBudgetSeqAccess {
            inner: seq,
            child_depth,
            limit: self.limit,
            side_error: self.side_error,
            reject_duplicate_keys: self.reject_duplicate_keys,
        })
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        let Some(child_depth) = self.remaining_depth.checked_sub(1) else {
            record_side_error(
                self.side_error,
                TypedErrorKind::DepthLimitExceeded { limit: self.limit },
            );
            return Err(de::Error::custom("depth limit exceeded"));
        };
        self.inner.visit_map(DepthBudgetMapAccess {
            inner: map,
            child_depth,
            limit: self.limit,
            side_error: self.side_error,
            seen_keys: self.reject_duplicate_keys.then(BTreeSet::new),
        })
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        self.inner.visit_enum(DepthBudgetEnumAccess {
            inner: data,
            remaining_depth: self.remaining_depth,
            limit: self.limit,
            side_error: self.side_error,
            reject_duplicate_keys: self.reject_duplicate_keys,
        })
    }
}

/// 包装子元素 `DeserializeSeed`，将扣减后的深度预算继续传递至嵌套容器。
struct DepthBudgetSeed<'a, S> {
    /// 被包装的调用方反序列化种子。
    inner: S,
    /// 子层剩余深度预算。
    remaining_depth: usize,
    /// 原始深度上限。
    limit: usize,
    /// 结构化错误旁路槽。
    side_error: &'a Cell<Option<TypedErrorKind>>,
    /// 是否拒绝映射内重复键。
    reject_duplicate_keys: bool,
}

impl<'de, 'a, S> DeserializeSeed<'de> for DepthBudgetSeed<'a, S>
where
    S: DeserializeSeed<'de>,
{
    type Value = S::Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.inner.deserialize(DepthBudgetDeserializer {
            inner: deserializer,
            remaining_depth: self.remaining_depth,
            limit: self.limit,
            side_error: self.side_error,
            reject_duplicate_keys: self.reject_duplicate_keys,
        })
    }
}

/// 带深度预算传递的序列访问包装器。
struct DepthBudgetSeqAccess<'a, A> {
    /// 底层序列访问器。
    inner: A,
    /// 元素层的剩余深度预算。
    child_depth: usize,
    /// 原始深度上限。
    limit: usize,
    /// 结构化错误旁路槽。
    side_error: &'a Cell<Option<TypedErrorKind>>,
    /// 是否拒绝映射内重复键。
    reject_duplicate_keys: bool,
}

impl<'de, 'a, A> SeqAccess<'de> for DepthBudgetSeqAccess<'a, A>
where
    A: SeqAccess<'de>,
{
    type Error = A::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        self.inner.next_element_seed(DepthBudgetSeed {
            inner: seed,
            remaining_depth: self.child_depth,
            limit: self.limit,
            side_error: self.side_error,
            reject_duplicate_keys: self.reject_duplicate_keys,
        })
    }

    fn size_hint(&self) -> Option<usize> {
        self.inner.size_hint()
    }
}

/// 带深度预算传递与可选单遍重复键拦截的映射访问包装器。
struct DepthBudgetMapAccess<'a, A> {
    /// 底层映射访问器。
    inner: A,
    /// 字段值层的剩余深度预算。
    child_depth: usize,
    /// 原始深度上限。
    limit: usize,
    /// 结构化错误旁路槽。
    side_error: &'a Cell<Option<TypedErrorKind>>,
    /// 当前映射作用域已见键集合；`Some` 时启用单遍重复键检测。
    seen_keys: Option<BTreeSet<String>>,
}

impl<'de, 'a, A> MapAccess<'de> for DepthBudgetMapAccess<'a, A>
where
    A: MapAccess<'de>,
{
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        if let Some(seen_keys) = self.seen_keys.as_mut() {
            self.inner.next_key_seed(DuplicateKeyCheckSeed {
                inner: seed,
                seen_keys,
                side_error: self.side_error,
            })
        } else {
            self.inner.next_key_seed(seed)
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.next_value_seed(DepthBudgetSeed {
            inner: seed,
            remaining_depth: self.child_depth,
            limit: self.limit,
            side_error: self.side_error,
            reject_duplicate_keys: self.seen_keys.is_some(),
        })
    }

    fn size_hint(&self) -> Option<usize> {
        self.inner.size_hint()
    }
}

/// 拦截映射键反序列化以在单遍解析中同步检测重复键的种子包装器。
struct DuplicateKeyCheckSeed<'a, 'k, S> {
    /// 被包装的键反序列化种子。
    inner: S,
    /// 当前映射作用域的已见键集合。
    seen_keys: &'k mut BTreeSet<String>,
    /// 结构化错误旁路槽。
    side_error: &'a Cell<Option<TypedErrorKind>>,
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

/// 透传枚举变体反序列化深度预算的访问器包装。
struct DepthBudgetEnumAccess<'a, A> {
    /// 底层枚举访问器。
    inner: A,
    /// 当前剩余深度预算。
    remaining_depth: usize,
    /// 原始深度上限。
    limit: usize,
    /// 结构化错误旁路槽。
    side_error: &'a Cell<Option<TypedErrorKind>>,
    /// 是否拒绝映射内重复键。
    reject_duplicate_keys: bool,
}

impl<'de, 'a, A> EnumAccess<'de> for DepthBudgetEnumAccess<'a, A>
where
    A: EnumAccess<'de>,
{
    type Error = A::Error;
    type Variant = DepthBudgetVariantAccess<'a, A::Variant>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let (value, variant) = self.inner.variant_seed(seed)?;
        Ok((
            value,
            DepthBudgetVariantAccess {
                inner: variant,
                remaining_depth: self.remaining_depth,
                limit: self.limit,
                side_error: self.side_error,
                reject_duplicate_keys: self.reject_duplicate_keys,
            },
        ))
    }
}

/// 透传枚举负载变体深度预算的访问器包装。
struct DepthBudgetVariantAccess<'a, A> {
    /// 底层变体访问器。
    inner: A,
    /// 当前剩余深度预算。
    remaining_depth: usize,
    /// 原始深度上限。
    limit: usize,
    /// 结构化错误旁路槽。
    side_error: &'a Cell<Option<TypedErrorKind>>,
    /// 是否拒绝映射内重复键。
    reject_duplicate_keys: bool,
}

impl<'de, 'a, A> VariantAccess<'de> for DepthBudgetVariantAccess<'a, A>
where
    A: VariantAccess<'de>,
{
    type Error = A::Error;

    fn unit_variant(self) -> Result<(), Self::Error> {
        self.inner.unit_variant()
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, Self::Error> {
        // 外部标签枚举负载由一层映射包装，消耗 1 层深度预算以防止递归枚举绕过保护。
        let Some(child_depth) = self.remaining_depth.checked_sub(1) else {
            record_side_error(
                self.side_error,
                TypedErrorKind::DepthLimitExceeded { limit: self.limit },
            );
            return Err(de::Error::custom("depth limit exceeded"));
        };
        self.inner.newtype_variant_seed(DepthBudgetSeed {
            inner: seed,
            remaining_depth: child_depth,
            limit: self.limit,
            side_error: self.side_error,
            reject_duplicate_keys: self.reject_duplicate_keys,
        })
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let Some(child_depth) = self.remaining_depth.checked_sub(1) else {
            record_side_error(
                self.side_error,
                TypedErrorKind::DepthLimitExceeded { limit: self.limit },
            );
            return Err(de::Error::custom("depth limit exceeded"));
        };
        self.inner.tuple_variant(
            len,
            DepthBudgetVisitor {
                inner: visitor,
                remaining_depth: child_depth,
                limit: self.limit,
                side_error: self.side_error,
                reject_duplicate_keys: self.reject_duplicate_keys,
            },
        )
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let Some(child_depth) = self.remaining_depth.checked_sub(1) else {
            record_side_error(
                self.side_error,
                TypedErrorKind::DepthLimitExceeded { limit: self.limit },
            );
            return Err(de::Error::custom("depth limit exceeded"));
        };
        self.inner.struct_variant(
            fields,
            DepthBudgetVisitor {
                inner: visitor,
                remaining_depth: child_depth,
                limit: self.limit,
                side_error: self.side_error,
                reject_duplicate_keys: self.reject_duplicate_keys,
            },
        )
    }
}
