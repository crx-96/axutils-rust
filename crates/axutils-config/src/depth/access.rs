//! 序列、映射与枚举负载的深度预算传递访问器包装。

use std::{cell::Cell, collections::BTreeSet};

use serde::de::{
    self, DeserializeSeed, Deserializer, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor,
};

use super::{
    DepthBudgetDeserializer, TypedErrorKind, dup_key::DuplicateKeyCheckSeed, record_side_error,
    visitor::DepthBudgetVisitor,
};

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
pub(super) struct DepthBudgetSeqAccess<'a, A> {
    /// 底层序列访问器。
    pub(super) inner: A,
    /// 元素层的剩余深度预算。
    pub(super) child_depth: usize,
    /// 原始深度上限。
    pub(super) limit: usize,
    /// 结构化错误旁路槽。
    pub(super) side_error: &'a Cell<Option<TypedErrorKind>>,
    /// 是否拒绝映射内重复键。
    pub(super) reject_duplicate_keys: bool,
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
pub(super) struct DepthBudgetMapAccess<'a, A> {
    /// 底层映射访问器。
    pub(super) inner: A,
    /// 字段值层的剩余深度预算。
    pub(super) child_depth: usize,
    /// 原始深度上限。
    pub(super) limit: usize,
    /// 结构化错误旁路槽。
    pub(super) side_error: &'a Cell<Option<TypedErrorKind>>,
    /// 当前映射作用域已见键集合；`Some` 时启用单遍重复键检测。
    pub(super) seen_keys: Option<BTreeSet<String>>,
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

/// 透传枚举变体反序列化深度预算的访问器包装。
pub(super) struct DepthBudgetEnumAccess<'a, A> {
    /// 底层枚举访问器。
    pub(super) inner: A,
    /// 当前剩余深度预算。
    pub(super) remaining_depth: usize,
    /// 原始深度上限。
    pub(super) limit: usize,
    /// 结构化错误旁路槽。
    pub(super) side_error: &'a Cell<Option<TypedErrorKind>>,
    /// 是否拒绝映射内重复键。
    pub(super) reject_duplicate_keys: bool,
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
pub(super) struct DepthBudgetVariantAccess<'a, A> {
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
