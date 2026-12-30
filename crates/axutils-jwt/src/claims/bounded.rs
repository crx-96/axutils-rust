//! 带深度、对象成员数、数组长度与重复键实时监控的嵌套反序列化器与访问器包装。

use std::{cell::RefCell, collections::BTreeSet, fmt};

use serde::{
    de::{self, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, Visitor},
    forward_to_deserialize_any,
};
use serde_json::{Deserializer as JsonDeserializer, value::RawValue};

use super::{
    DecodeState, MAX_CLAIMS_DEPTH,
    access::{BoundedEnumAccess, BoundedMapAccess, BoundedSeqAccess},
    budget::{BudgetOnlySeed, validate_raw_value_budget},
};

/// 包装内层 `DeserializeSeed`，将底层 `Deserializer` 包入 [`BoundedDeserializer`]。
pub(super) struct BoundedSeed<'a, 'de, S> {
    /// 目标值的反序列化种子。
    pub(super) inner: S,
    /// 当前外层容器深度。
    pub(super) depth: usize,
    /// 共享预算状态。
    pub(super) state: &'a RefCell<DecodeState<'de>>,
}

impl<'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for BoundedSeed<'_, 'de, S> {
    type Value = S::Value;

    /// 将任意子值反序列化置于深度与资源预算监控之下。
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        self.inner.deserialize(BoundedDeserializer {
            inner: deserializer,
            depth: self.depth,
            state: self.state,
        })
    }
}

/// 带深度、对象成员数、数组长度与重复键实时监控的通用反序列化器包装。
pub(super) struct BoundedDeserializer<'a, 'de, D> {
    /// 被包装的底层反序列化器。
    pub(super) inner: D,
    /// 当前所处容器深度（根对象成员值为 1）。
    pub(super) depth: usize,
    /// 共享预算状态。
    pub(super) state: &'a RefCell<DecodeState<'de>>,
}

impl<'a, 'de, D> BoundedDeserializer<'a, 'de, D> {
    /// 将调用方访问器包入 [`BoundedVisitor`] 以监控所有容器节点。
    fn wrap_visitor<V>(&self, visitor: V) -> BoundedVisitor<'a, 'de, V> {
        BoundedVisitor {
            inner: visitor,
            depth: self.depth,
            state: self.state,
        }
    }
}

impl<'a, 'de, D> de::Deserializer<'de> for BoundedDeserializer<'a, 'de, D>
where
    D: de::Deserializer<'de>,
{
    type Error = D::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_any(wrapped)
    }

    /// 标量类型直接透传给底层反序列化器，避免在下游启用 `serde_json/arbitrary_precision` 时
    /// 经由 `deserialize_any` 退化为 `$serde_json::private::Number` 合成 map 而破坏强类型解码。
    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_bool(visitor)
    }

    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_i8(visitor)
    }

    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_i16(visitor)
    }

    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_i32(visitor)
    }

    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_i64(visitor)
    }

    /// 128 位有符号整数显式转发，防止 `serde_json::deserialize_any` 退化为 `f64` 丢精度。
    fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_i128(visitor)
    }

    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_u8(visitor)
    }

    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_u16(visitor)
    }

    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_u32(visitor)
    }

    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_u64(visitor)
    }

    /// 128 位无符号整数显式转发，防止 `serde_json::deserialize_any` 退化为 `f64` 丢精度。
    fn deserialize_u128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_u128(visitor)
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_f32(visitor)
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_f64(visitor)
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_char(visitor)
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_str(visitor)
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_string(visitor)
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_unit(visitor)
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_unit_struct(name, visitor)
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_identifier(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_option(wrapped)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        if name == "$serde_json::private::RawValue" {
            let raw = <&'de RawValue as de::Deserialize>::deserialize(self.inner)?;
            validate_raw_value_budget(raw, self.depth, self.state)?;
            let mut sub = JsonDeserializer::from_str(raw.get());
            let value = sub
                .deserialize_newtype_struct(name, visitor)
                .map_err(de::Error::custom)?;
            sub.end().map_err(de::Error::custom)?;
            return Ok(value);
        }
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

    /// 即使目标结构体忽略未知字段，也通过 [`BudgetOnlySeed`] 完整校验该子树预算与重复键。
    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        BudgetOnlySeed {
            depth: self.depth,
            state: self.state,
        }
        .deserialize(self.inner)?;
        visitor.visit_unit()
    }

    // 字节序列在 JSON 中可能以数组形式出现，继续经 `deserialize_any` 转发以受容器预算约束。
    forward_to_deserialize_any! {
        bytes byte_buf
    }

    fn is_human_readable(&self) -> bool {
        self.inner.is_human_readable()
    }
}

/// 包装内层 `Visitor`，拦截所有容器与递归入口并施加深度和预算限制。
pub(super) struct BoundedVisitor<'a, 'de, V> {
    /// 被包装的目标访问器。
    pub(super) inner: V,
    /// 当前外层深度。
    pub(super) depth: usize,
    /// 共享预算状态。
    pub(super) state: &'a RefCell<DecodeState<'de>>,
}

impl<'de, V: Visitor<'de>> Visitor<'de> for BoundedVisitor<'_, 'de, V> {
    type Value = V::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.expecting(formatter)
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
        self.inner.visit_bool(value)
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        self.inner.visit_i64(value)
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        self.inner.visit_u64(value)
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
        self.inner.visit_f64(value)
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        self.inner.visit_str(value)
    }

    fn visit_borrowed_str<E: de::Error>(self, value: &'de str) -> Result<Self::Value, E> {
        self.inner.visit_borrowed_str(value)
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
        self.inner.visit_string(value)
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        self.inner.visit_none()
    }

    fn visit_some<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        self.inner.visit_some(BoundedDeserializer {
            inner: deserializer,
            depth: self.depth,
            state: self.state,
        })
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        self.inner.visit_unit()
    }

    fn visit_newtype_struct<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        self.inner.visit_newtype_struct(BoundedDeserializer {
            inner: deserializer,
            depth: self.depth,
            state: self.state,
        })
    }

    /// 进入嵌套数组时递增深度，并保证即使调用方提前停止也耗尽剩余元素以校验长度与子树预算。
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        let next_depth = self.depth + 1;
        if next_depth > MAX_CLAIMS_DEPTH {
            self.state.borrow_mut().budget_error = true;
            return Err(de::Error::custom("claims container depth limit exceeded"));
        }
        let mut access = BoundedSeqAccess {
            inner: seq,
            depth: next_depth,
            state: self.state,
            count: 0,
            exhausted: false,
        };
        let result = self.inner.visit_seq(&mut access);
        if result.is_ok() && !access.exhausted {
            access.drain_remaining()?;
        }
        result
    }

    /// 进入嵌套对象时递增深度，并保证即使调用方提前停止也耗尽剩余字段以校验排重与成员预算。
    ///
    /// 注：入口 `check_container_depth` 已在字节层面严格保证任何真实 JSON 容器嵌套深度均不超过
    /// [`MAX_CLAIMS_DEPTH`]；当下游启用 `serde_json/arbitrary_precision` 且处于最深层时，
    /// `serde_json` 会将标量数字以合成单键 map（`$serde_json::private::Number`）提交给 `visit_map`，
    /// 此时在 `MAX_CLAIMS_DEPTH + 1` 处直通该合成标量以免误判为超深容器。
    fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
        let next_depth = self.depth + 1;
        if next_depth > MAX_CLAIMS_DEPTH + 1 {
            self.state.borrow_mut().budget_error = true;
            return Err(de::Error::custom("claims container depth limit exceeded"));
        }
        let mut access = BoundedMapAccess {
            inner: map,
            depth: next_depth,
            state: self.state,
            keys: BTreeSet::new(),
            exhausted: false,
        };
        let result = self.inner.visit_map(&mut access);
        if result.is_ok() && !access.exhausted {
            access.drain_remaining()?;
        }
        result
    }

    /// 包装枚举访问器，确保枚举变体负载同样受到深度与资源预算约束。
    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        self.inner.visit_enum(BoundedEnumAccess {
            inner: data,
            depth: self.depth,
            state: self.state,
        })
    }
}
