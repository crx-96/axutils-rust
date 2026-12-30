//! 拦截容器入口并向下扣减传递深度预算的 `serde::de::Visitor` 包装器。

use std::{cell::Cell, collections::BTreeSet, fmt};

use serde::de::{self, Deserializer, EnumAccess, MapAccess, SeqAccess, Visitor};

use super::{
    DepthBudgetDeserializer, TypedErrorKind,
    access::{DepthBudgetEnumAccess, DepthBudgetMapAccess, DepthBudgetSeqAccess},
    record_side_error,
};

/// 拦截容器入口（数组/映射/枚举/newtype/option）并向下传递剩余深度预算的访客包装器。
pub(super) struct DepthBudgetVisitor<'a, V> {
    /// 被包装的调用方访客。
    pub(super) inner: V,
    /// 当前节点剩余允许的容器深度。
    pub(super) remaining_depth: usize,
    /// 原始深度上限。
    pub(super) limit: usize,
    /// 结构化错误旁路槽。
    pub(super) side_error: &'a Cell<Option<TypedErrorKind>>,
    /// 是否拒绝映射内重复键。
    pub(super) reject_duplicate_keys: bool,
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
