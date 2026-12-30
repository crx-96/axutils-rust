//! 顶层单遍 JSON 对象反序列化器与标准声明流式捕获包装器。

use std::{borrow::Cow, cell::RefCell, collections::BTreeSet, fmt};

use serde::{
    de::{self, DeserializeSeed, MapAccess, Visitor},
    forward_to_deserialize_any,
};
use serde_json::{Deserializer as JsonDeserializer, value::RawValue};

use super::{
    DecodeState, MAX_OBJECT_MEMBERS,
    access::JsonKeyDeserializer,
    bounded::{BoundedDeserializer, BoundedSeed},
    budget::{AuditRootVisitor, BudgetOnlySeed, validate_raw_container_budget},
    standard::StandardField,
};
use crate::header::BorrowedStr;

/// 顶层单遍反序列化器，强制根节点为 JSON object 并同步捕获标准声明与校验预算。
pub(super) struct RootClaimsDeserializer<'a, 'de, D> {
    /// 底层 `serde_json` 反序列化器。
    pub(super) inner: D,
    /// 共享预算与标准声明状态。
    pub(super) state: &'a RefCell<DecodeState<'de>>,
}

impl<'a, 'de, D> RootClaimsDeserializer<'a, 'de, D> {
    /// 将根对象的期望访问器包装为 [`RootMapVisitor`] 并转发到底层 `deserialize_map`。
    fn forward_root_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        self.inner.deserialize_map(RootMapVisitor {
            inner: visitor,
            state: self.state,
        })
    }
}

impl<'a, 'de, D> de::Deserializer<'de> for RootClaimsDeserializer<'a, 'de, D>
where
    D: de::Deserializer<'de>,
{
    type Error = D::Error;

    /// `serde_json::Value`、untagged enum 与 `#[serde(flatten)]` 均经此入口消费根对象。
    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.forward_root_map(visitor)
    }

    /// 强类型 map 经此入口消费根对象。
    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.forward_root_map(visitor)
    }

    /// 强类型结构体经此入口消费根对象。
    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.forward_root_map(visitor)
    }

    /// 支持新类型包装的 claims 结构体；`serde_json::value::RawValue` 特殊标记新类型直接透传原文，
    /// 随后由 `decode_and_validate_claims` 统一执行根对象结构预算审计与标准声明校验。
    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        if name == "$serde_json::private::RawValue" {
            return self.inner.deserialize_newtype_struct(name, visitor);
        }
        visitor.visit_newtype_struct(self)
    }

    /// 支持 `Option<Claims>` 目标类型，由于根必须是对象而非 `null`，始终走 `visit_some`。
    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_some(self)
    }

    /// 即便目标类型完全忽略根载荷，也必须完整校验根对象结构预算并捕获标准声明。
    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner
            .deserialize_map(AuditRootVisitor { state: self.state })?;
        self.state.borrow_mut().root_exhausted = true;
        visitor.visit_unit()
    }

    // 根载荷必然是 JSON 对象，所有标量、序列与枚举入口统一转发至 `deserialize_any`，
    // 由 `RootMapVisitor` 报告类型不匹配并由冷路径保底“结构 > 标准声明 > 业务类型”的错误优先级。
    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct seq tuple tuple_struct enum identifier
    }

    /// 透传底层可读性标志（JSON 恒为人类可读格式）。
    fn is_human_readable(&self) -> bool {
        self.inner.is_human_readable()
    }
}

/// 根对象访问器包装器：拦截 `visit_map` 并保证即使调用方提前返回也耗尽全部剩余字段。
struct RootMapVisitor<'a, 'de, V> {
    /// 调用方目标类型的访问器。
    inner: V,
    /// 共享预算与标准声明状态。
    state: &'a RefCell<DecodeState<'de>>,
}

impl<'de, V: Visitor<'de>> Visitor<'de> for RootMapVisitor<'_, 'de, V> {
    type Value = V::Value;

    /// 转发期望类型描述。
    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.expecting(formatter)
    }

    /// 用 [`RootMapAccess`] 包装顶层 map，并在调用方提前结束时补全剩余字段校验。
    fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
        let mut access = RootMapAccess {
            inner: map,
            state: self.state,
            keys: BTreeSet::new(),
            pending_standard: None,
            exhausted: false,
        };
        let result = self.inner.visit_map(&mut access);
        if result.is_ok() && !access.exhausted {
            access.drain_remaining()?;
        }
        if access.exhausted {
            self.state.borrow_mut().root_exhausted = true;
        }
        result
    }
}

/// 顶层 `MapAccess` 包装器：在单遍流式读取中完成顶层排重、成员计数、标准声明捕获与受限子树转发。
struct RootMapAccess<'a, 'de, M> {
    /// 底层 `serde_json` 的 `MapAccess`。
    inner: M,
    /// 共享预算与标准声明状态。
    state: &'a RefCell<DecodeState<'de>>,
    /// 已解码的顶层键集合，用于成员上限与等价转义重复键检测。
    keys: BTreeSet<Cow<'de, str>>,
    /// 当前键若命中 6 个标准声明之一，暂存对应标记供紧随其后的 `next_value_seed` 捕获。
    pending_standard: Option<StandardField>,
    /// 底层 map 是否已返回 `None`。
    exhausted: bool,
}

impl<'de, M: MapAccess<'de>> RootMapAccess<'_, 'de, M> {
    /// 当调用方 `Visitor` 提前停止读取时，消费剩余顶层成员以完成预算检查与标准声明捕获。
    fn drain_remaining(&mut self) -> Result<(), M::Error> {
        if let Some(field) = self.pending_standard.take() {
            let raw = self.inner.next_value::<&'de RawValue>()?;
            validate_raw_container_budget(raw, self.state)?;
            self.state.borrow_mut().record_standard(field, raw);
        }
        while let Some(BorrowedStr(key)) = self.inner.next_key::<BorrowedStr<'de>>()? {
            if self.keys.len() >= MAX_OBJECT_MEMBERS {
                self.state.borrow_mut().budget_error = true;
                return Err(de::Error::custom("claims object member limit exceeded"));
            }
            let standard_field = StandardField::from_key(key.as_ref());
            if !self.keys.insert(key) {
                self.state.borrow_mut().budget_error = true;
                return Err(de::Error::custom("duplicate claims object key"));
            }
            if let Some(field) = standard_field {
                let raw = self.inner.next_value::<&'de RawValue>()?;
                validate_raw_container_budget(raw, self.state)?;
                self.state.borrow_mut().record_standard(field, raw);
            } else {
                self.inner.next_value_seed(BudgetOnlySeed {
                    depth: 1,
                    state: self.state,
                })?;
            }
        }
        self.exhausted = true;
        Ok(())
    }
}

impl<'de, M: MapAccess<'de>> MapAccess<'de> for RootMapAccess<'_, 'de, M> {
    type Error = M::Error;

    /// 读取并去重顶层键，记录标准声明命中标记，随后零二次解析转发给目标键种子。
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
        self.pending_standard = StandardField::from_key(key.as_ref());
        if !self.keys.insert(key.clone()) {
            self.state.borrow_mut().budget_error = true;
            return Err(de::Error::custom("duplicate claims object key"));
        }
        seed.deserialize(JsonKeyDeserializer::new(&key)).map(Some)
    }

    /// 对标准声明借用 `&'de RawValue` 并顺手转发给 `seed`；普通业务字段直接走受限反序列化器。
    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        if let Some(field) = self.pending_standard.take() {
            let raw = self.inner.next_value::<&'de RawValue>()?;
            validate_raw_container_budget(raw, self.state)?;
            self.state.borrow_mut().record_standard(field, raw);
            let mut sub = JsonDeserializer::from_str(raw.get());
            let bounded = BoundedDeserializer {
                inner: &mut sub,
                depth: 1,
                state: self.state,
            };
            let value = seed.deserialize(bounded).map_err(de::Error::custom)?;
            sub.end().map_err(de::Error::custom)?;
            Ok(value)
        } else {
            self.inner.next_value_seed(BoundedSeed {
                inner: seed,
                depth: 1,
                state: self.state,
            })
        }
    }
}
