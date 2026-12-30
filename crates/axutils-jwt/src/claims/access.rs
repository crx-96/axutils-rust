//! 嵌套对象、数组、枚举访问器包装与已解码 JSON 对象键重放反序列化器。

use std::{borrow::Cow, cell::RefCell, collections::BTreeSet, marker::PhantomData};

use serde::{
    de::{
        self, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor,
        value::{BorrowedStrDeserializer, StrDeserializer},
    },
    forward_to_deserialize_any,
};

use super::{
    DecodeState, MAX_ARRAY_ELEMENTS, MAX_OBJECT_MEMBERS,
    bounded::{BoundedSeed, BoundedVisitor},
    budget::BudgetOnlySeed,
};
use crate::header::BorrowedStr;

/// 嵌套对象的 `MapAccess` 包装器，检查成员上限、重复键并透传深度到子值。
pub(super) struct BoundedMapAccess<'a, 'de, M> {
    /// 底层 `MapAccess`。
    pub(super) inner: M,
    /// 当前对象所处的容器深度。
    pub(super) depth: usize,
    /// 共享预算状态。
    pub(super) state: &'a RefCell<DecodeState<'de>>,
    /// 本层对象已出现的解码键集合。
    pub(super) keys: BTreeSet<Cow<'de, str>>,
    /// 底层对象是否已消费完毕。
    pub(super) exhausted: bool,
}

impl<'de, M: MapAccess<'de>> BoundedMapAccess<'_, 'de, M> {
    /// 消费并校验调用方未读取的剩余对象成员。
    pub(super) fn drain_remaining(&mut self) -> Result<(), M::Error> {
        while let Some(BorrowedStr(key)) = self.inner.next_key::<BorrowedStr<'de>>()? {
            if self.keys.len() >= MAX_OBJECT_MEMBERS {
                self.state.borrow_mut().budget_error = true;
                return Err(de::Error::custom("claims object member limit exceeded"));
            }
            if !self.keys.insert(key) {
                self.state.borrow_mut().budget_error = true;
                return Err(de::Error::custom("duplicate claims object key"));
            }
            self.inner.next_value_seed(BudgetOnlySeed {
                depth: self.depth,
                state: self.state,
            })?;
        }
        self.exhausted = true;
        Ok(())
    }
}

impl<'de, M: MapAccess<'de>> MapAccess<'de> for BoundedMapAccess<'_, 'de, M> {
    type Error = M::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        let Some(BorrowedStr(key)) = self.inner.next_key::<BorrowedStr<'de>>()? else {
            self.exhausted = true;
            return Ok(None);
        };
        if self.keys.len() >= MAX_OBJECT_MEMBERS {
            self.state.borrow_mut().budget_error = true;
            return Err(de::Error::custom("claims object member limit exceeded"));
        }
        if !self.keys.insert(key.clone()) {
            self.state.borrow_mut().budget_error = true;
            return Err(de::Error::custom("duplicate claims object key"));
        }
        seed.deserialize(JsonKeyDeserializer::new(&key)).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.next_value_seed(BoundedSeed {
            inner: seed,
            depth: self.depth,
            state: self.state,
        })
    }
}

/// 嵌套数组的 `SeqAccess` 包装器，检查元素数量上限并透传深度到子元素。
pub(super) struct BoundedSeqAccess<'a, 'de, A> {
    /// 底层 `SeqAccess`。
    pub(super) inner: A,
    /// 当前数组所处的容器深度。
    pub(super) depth: usize,
    /// 共享预算状态。
    pub(super) state: &'a RefCell<DecodeState<'de>>,
    /// 已读取的元素计数。
    pub(super) count: usize,
    /// 底层数组是否已消费完毕。
    pub(super) exhausted: bool,
}

impl<'de, A: SeqAccess<'de>> BoundedSeqAccess<'_, 'de, A> {
    /// 消费并校验调用方未读取的剩余数组元素。
    pub(super) fn drain_remaining(&mut self) -> Result<(), A::Error> {
        while self
            .inner
            .next_element_seed(BudgetOnlySeed {
                depth: self.depth,
                state: self.state,
            })?
            .is_some()
        {
            self.count += 1;
            if self.count > MAX_ARRAY_ELEMENTS {
                self.state.borrow_mut().budget_error = true;
                return Err(de::Error::custom("claims array element limit exceeded"));
            }
        }
        self.exhausted = true;
        Ok(())
    }
}

impl<'de, A: SeqAccess<'de>> SeqAccess<'de> for BoundedSeqAccess<'_, 'de, A> {
    type Error = A::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        let next = self.inner.next_element_seed(BoundedSeed {
            inner: seed,
            depth: self.depth,
            state: self.state,
        })?;
        match next {
            Some(value) => {
                self.count += 1;
                if self.count > MAX_ARRAY_ELEMENTS {
                    self.state.borrow_mut().budget_error = true;
                    return Err(de::Error::custom("claims array element limit exceeded"));
                }
                Ok(Some(value))
            }
            None => {
                self.exhausted = true;
                Ok(None)
            }
        }
    }
}

/// 枚举反序列化入口的受限包装器。
pub(super) struct BoundedEnumAccess<'a, 'de, A> {
    /// 底层 `EnumAccess`。
    pub(super) inner: A,
    /// 当前外层容器深度。
    pub(super) depth: usize,
    /// 共享预算状态。
    pub(super) state: &'a RefCell<DecodeState<'de>>,
}

impl<'a, 'de, A: EnumAccess<'de>> EnumAccess<'de> for BoundedEnumAccess<'a, 'de, A> {
    type Error = A::Error;
    type Variant = BoundedVariantAccess<'a, 'de, A::Variant>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let (variant, access) = self.inner.variant_seed(seed)?;
        Ok((
            variant,
            BoundedVariantAccess {
                inner: access,
                depth: self.depth,
                state: self.state,
            },
        ))
    }
}

/// 枚举变体负载的受限包装器。
pub(super) struct BoundedVariantAccess<'a, 'de, A> {
    /// 底层 `VariantAccess`。
    inner: A,
    /// 当前外层容器深度。
    depth: usize,
    /// 共享预算状态。
    state: &'a RefCell<DecodeState<'de>>,
}

impl<'de, A: VariantAccess<'de>> VariantAccess<'de> for BoundedVariantAccess<'_, 'de, A> {
    type Error = A::Error;

    fn unit_variant(self) -> Result<(), Self::Error> {
        self.inner.unit_variant()
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, Self::Error> {
        self.inner.newtype_variant_seed(BoundedSeed {
            inner: seed,
            depth: self.depth,
            state: self.state,
        })
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.tuple_variant(
            len,
            BoundedVisitor {
                inner: visitor,
                depth: self.depth,
                state: self.state,
            },
        )
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.struct_variant(
            fields,
            BoundedVisitor {
                inner: visitor,
                depth: self.depth,
                state: self.state,
            },
        )
    }
}

/// 将已解码的 JSON 对象键（`Cow<'de, str>`）重放给目标键 `DeserializeSeed` 的轻量反序列化器。
///
/// 优先保留零拷贝借用（`visit_borrowed_str`），并兼容 `serde_json` 对整数/布尔/枚举键的解析语义。
pub(super) struct JsonKeyDeserializer<'a, 'de, E> {
    /// 已解码并完成去重检查的键名引用。
    key: &'a Cow<'de, str>,
    /// 关联的底层反序列化错误类型标记。
    marker: PhantomData<fn() -> E>,
}

impl<'a, 'de, E> JsonKeyDeserializer<'a, 'de, E> {
    /// 构造指向已解码键名的轻量反序列化器。
    pub(super) fn new(key: &'a Cow<'de, str>) -> Self {
        Self {
            key,
            marker: PhantomData,
        }
    }

    /// 将键名以借用或普通切片形式提交给 `Visitor`。
    fn forward_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, E>
    where
        E: de::Error,
    {
        match self.key {
            Cow::Borrowed(text) => visitor.visit_borrowed_str(text),
            Cow::Owned(text) => visitor.visit_str(text),
        }
    }
}

impl<'de, E: de::Error> de::Deserializer<'de> for JsonKeyDeserializer<'_, 'de, E> {
    type Error = E;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.forward_str(visitor)
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.key.as_ref() {
            "true" => visitor.visit_bool(true),
            "false" => visitor.visit_bool(false),
            _ => Err(de::Error::custom("invalid boolean map key")),
        }
    }

    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let value = self
            .key
            .parse::<i64>()
            .map_err(|_| de::Error::custom("invalid integer map key"))?;
        visitor.visit_i64(value)
    }

    fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let value = self
            .key
            .parse::<i128>()
            .map_err(|_| de::Error::custom("invalid i128 map key"))?;
        visitor.visit_i128(value)
    }

    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let value = self
            .key
            .parse::<u64>()
            .map_err(|_| de::Error::custom("invalid unsigned integer map key"))?;
        visitor.visit_u64(value)
    }

    fn deserialize_u128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let value = self
            .key
            .parse::<u128>()
            .map_err(|_| de::Error::custom("invalid u128 map key"))?;
        visitor.visit_u128(value)
    }

    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_i64(visitor)
    }

    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_i64(visitor)
    }

    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_i64(visitor)
    }

    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_u64(visitor)
    }

    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_u64(visitor)
    }

    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_u64(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_some(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        match self.key {
            Cow::Borrowed(text) => {
                BorrowedStrDeserializer::<E>::new(text).deserialize_enum(name, variants, visitor)
            }
            Cow::Owned(text) => {
                StrDeserializer::<E>::new(text).deserialize_enum(name, variants, visitor)
            }
        }
    }

    // 字符串、标识符、单字符及其他不支持作为 JSON 对象键的目标类型均通过 `deserialize_any` 转发。
    forward_to_deserialize_any! {
        f32 f64 char str string bytes byte_buf unit unit_struct
        seq tuple tuple_struct map struct identifier ignored_any
    }
}
