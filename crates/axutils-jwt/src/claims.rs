//! 已认证 JWT 载荷的 Base64URL 解码、单遍有界 JSON 反序列化与标准声明校验。
//!
//! 本模块实现两类路径：
//! - 签发预检（[`preflight_claims`]）：在服务端序列化后单遍检查字节上限（32 KiB）、
//!   容器深度（32 层）、对象成员数（256）、数组元素数（256）与重复键。
//! - 验签后单遍解码（[`decode_and_validate_claims`]）：**仅在密码学验签通过后调用**，
//!   在单次 `serde_json::Deserializer` 扫描中同步完成结构/资源预算检查、重复键拦截、
//!   6 个标准声明（`exp`/`nbf`/`iat`/`aud`/`iss`/`sub`）捕获以及调用方目标类型 `T` 的
//!   反序列化（将旧版 3 遍 JSON 解析压缩为 1 遍）。

use std::{borrow::Cow, cell::RefCell, collections::BTreeSet, fmt, marker::PhantomData};

use axutils_codec::base64::{self, Base64Options};
use serde::{
    de::{
        self, DeserializeOwned, DeserializeSeed, Deserializer as _, EnumAccess, MapAccess,
        SeqAccess, VariantAccess, Visitor,
        value::{BorrowedStrDeserializer, StrDeserializer},
    },
    forward_to_deserialize_any,
};
use serde_json::{Deserializer as JsonDeserializer, value::RawValue};

use crate::{
    config::{JwtValidation, MAX_ALLOWLIST_ITEMS, MAX_CLAIM_STRING_BYTES},
    error::JwtError,
    header::BorrowedStr,
};

/// Base64URL 解码后的 claims JSON 最大字节上限（32 KiB）。
pub(crate) const MAX_CLAIMS_BYTES: usize = 32 * 1024;
/// 包含根对象在内，允许同时打开的最大 JSON 容器嵌套深度。
pub(crate) const MAX_CLAIMS_DEPTH: usize = 32;
/// 单个 JSON 对象允许的最大成员数量。
const MAX_OBJECT_MEMBERS: usize = 256;
/// 单个 JSON 数组允许的最大元素数量。
const MAX_ARRAY_ELEMENTS: usize = 256;

/// 解码已通过验签的 payload 段；Base64URL 编码错误保留独立错误分段。
pub(crate) fn decode_payload(payload: &str) -> Result<Vec<u8>, JwtError> {
    base64::decode(payload, Base64Options::URL_SAFE_NO_PAD).map_err(|_| JwtError::InvalidToken {
        segment: "payload_base64",
    })
}

/// 签发阶段的结构与资源预算预检，检查字节上限、根对象类型、深度、成员数、数组长度与重复键。
pub(crate) fn preflight_claims(payload: &[u8]) -> Result<(), JwtError> {
    if payload.len() > MAX_CLAIMS_BYTES {
        return Err(JwtError::InvalidToken {
            segment: "claims_size",
        });
    }
    // 常数空间前置扫描容器深度，物理阻断任意深层递归。
    check_container_depth(payload)?;
    let state = RefCell::new(DecodeState::default());
    let mut deserializer = JsonDeserializer::from_slice(payload);
    deserializer
        .deserialize_map(BudgetOnlyRootVisitor { state: &state })
        .and_then(|()| deserializer.end())
        .map_err(|_| JwtError::InvalidToken { segment: "claims" })
}

/// 验签通过后，单遍完成有界 JSON 反序列化、标准声明校验与目标业务类型 `T` 解码。
///
/// 正常热路径仅对 `payload` 执行单遍 `serde_json::Deserializer` 扫描：同步执行容器深度、
/// 对象成员数、数组元素数、重复键检测，零拷贝借用 6 个标准声明原文切片，并直接填充目标
/// 类型 `T`。仅当目标类型 `T` 与 JSON 结构不匹配导致中途停止时，才在冷路径补采剩余字段，
/// 从而严格维持“结构预算错误 > 标准声明错误 > 目标类型错误”的稳定错误优先级。
pub(crate) fn decode_and_validate_claims<T: DeserializeOwned>(
    payload: &[u8],
    validation: &JwtValidation,
    now: Option<u64>,
) -> Result<T, JwtError> {
    if payload.len() > MAX_CLAIMS_BYTES {
        return Err(JwtError::InvalidToken {
            segment: "claims_size",
        });
    }
    // 常数空间线性扫描容器深度，保证后续反序列化器绝不会触及深层调用栈。
    check_container_depth(payload)?;

    let state = RefCell::new(DecodeState::default());
    let mut deserializer = JsonDeserializer::from_slice(payload);
    let root = RootClaimsDeserializer {
        inner: &mut deserializer,
        state: &state,
    };
    let value_result = T::deserialize(root);

    match value_result {
        Ok(value) => {
            if deserializer.end().is_err() {
                return Err(JwtError::InvalidToken { segment: "claims" });
            }
            let (budget_error, root_exhausted) = {
                let state_ref = state.borrow();
                (state_ref.budget_error, state_ref.root_exhausted)
            };
            if budget_error {
                return Err(JwtError::InvalidToken { segment: "claims" });
            }
            if root_exhausted {
                let state_ref = state.borrow();
                validate_standard_claims(&state_ref.standard, validation, now)?;
            } else {
                // 目标类型如 `Box<RawValue>` 直接透传读取了根原文，补跑一次有界审计与标准声明提取。
                let standard = audit_and_extract_standard_claims(payload)?;
                validate_standard_claims(&standard, validation, now)?;
            }
            Ok(value)
        }
        Err(_) => {
            let (budget_error, root_exhausted) = {
                let state_ref = state.borrow();
                (state_ref.budget_error, state_ref.root_exhausted)
            };
            if budget_error {
                return Err(JwtError::InvalidToken { segment: "claims" });
            }
            if root_exhausted {
                // 顶层字段与预算已全部扫描完毕，优先按已捕获的标准声明报告声明错误。
                let state_ref = state.borrow();
                validate_standard_claims(&state_ref.standard, validation, now)?;
                return Err(JwtError::InvalidToken { segment: "claims" });
            }
            // 冷路径：`T` 在根部或中途因类型不匹配提前终止，补扫结构预算与完整标准声明以维持错误优先级。
            let standard = audit_and_extract_standard_claims(payload)?;
            validate_standard_claims(&standard, validation, now)?;
            Err(JwtError::InvalidToken { segment: "claims" })
        }
    }
}

/// 常数空间线性扫描 JSON 容器开闭符深度；完整语法与转义规则由后续 JSON 解析器验证。
fn check_container_depth(payload: &[u8]) -> Result<(), JwtError> {
    let mut depth = 0_usize;
    let mut in_string = false;
    let mut bytes = payload.iter();
    while let Some(byte) = bytes.next() {
        match byte {
            // 跳过字符串内转义序列的后续字节，避免将转义引号误判为字符串结束。
            b'\\' if in_string => {
                bytes.next();
            }
            b'"' => in_string = !in_string,
            b'{' | b'[' if !in_string => {
                depth += 1;
                if depth > MAX_CLAIMS_DEPTH {
                    return Err(JwtError::InvalidToken { segment: "claims" });
                }
            }
            b'}' | b']' if !in_string => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

/// 冷路径辅助：当目标类型 `T` 因类型不匹配提前失败时，独立校验结构预算并提取全部标准声明。
fn audit_and_extract_standard_claims(payload: &[u8]) -> Result<StandardClaims<'_>, JwtError> {
    let state = RefCell::new(DecodeState::default());
    let mut deserializer = JsonDeserializer::from_slice(payload);
    deserializer
        .deserialize_map(AuditRootVisitor { state: &state })
        .and_then(|()| deserializer.end())
        .map_err(|_| JwtError::InvalidToken { segment: "claims" })?;
    let state = state.into_inner();
    if state.budget_error {
        return Err(JwtError::InvalidToken { segment: "claims" });
    }
    Ok(state.standard)
}

/// 顶层载荷中需要校验的 6 个标准声明原文借用切片，保留原始数字与显式 `null` 以精确分类错误。
#[derive(Default)]
struct StandardClaims<'de> {
    /// `exp` 过期时间声明原文。
    exp: Option<&'de RawValue>,
    /// `nbf` 生效时间声明原文。
    nbf: Option<&'de RawValue>,
    /// `iat` 签发时间声明原文。
    iat: Option<&'de RawValue>,
    /// `aud` 受众声明原文。
    aud: Option<&'de RawValue>,
    /// `iss` 签发方声明原文。
    iss: Option<&'de RawValue>,
    /// `sub` 主体声明原文。
    sub: Option<&'de RawValue>,
}

/// 识别到的顶层标准声明键枚举。
#[derive(Clone, Copy)]
enum StandardField {
    /// `exp` 字段。
    Exp,
    /// `nbf` 字段。
    Nbf,
    /// `iat` 字段。
    Iat,
    /// `aud` 字段。
    Aud,
    /// `iss` 字段。
    Iss,
    /// `sub` 字段。
    Sub,
}

impl StandardField {
    /// 尝试将解码后的顶层 JSON 键名识别为 6 个标准声明之一。
    fn from_key(key: &str) -> Option<Self> {
        match key {
            "exp" => Some(Self::Exp),
            "nbf" => Some(Self::Nbf),
            "iat" => Some(Self::Iat),
            "aud" => Some(Self::Aud),
            "iss" => Some(Self::Iss),
            "sub" => Some(Self::Sub),
            _ => None,
        }
    }
}

/// 单遍解码期间跨顶层和嵌套访问器共享的预算与标准声明捕获状态。
#[derive(Default)]
struct DecodeState<'de> {
    /// 是否触发了深度、成员数、数组长度或重复键等结构预算错误。
    budget_error: bool,
    /// 顶层 JSON 对象是否已消费至末尾。
    root_exhausted: bool,
    /// 捕获的 6 个标准声明原文切片。
    standard: StandardClaims<'de>,
}

impl<'de> DecodeState<'de> {
    /// 记录指定标准声明的原始 JSON 值切片。
    fn record_standard(&mut self, field: StandardField, raw: &'de RawValue) {
        match field {
            StandardField::Exp => self.standard.exp = Some(raw),
            StandardField::Nbf => self.standard.nbf = Some(raw),
            StandardField::Iat => self.standard.iat = Some(raw),
            StandardField::Aud => self.standard.aud = Some(raw),
            StandardField::Iss => self.standard.iss = Some(raw),
            StandardField::Sub => self.standard.sub = Some(raw),
        }
    }
}

/// 仅执行结构与资源预算校验的根对象访问器（用于 `encode` 阶段的 `preflight_claims`）。
struct BudgetOnlyRootVisitor<'a, 'de> {
    /// 共享预算状态引用。
    state: &'a RefCell<DecodeState<'de>>,
}

impl<'de> Visitor<'de> for BudgetOnlyRootVisitor<'_, 'de> {
    type Value = ();

    /// 描述期望的根对象类型。
    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a bounded JWT claims object")
    }

    /// 遍历根对象成员，校验成员上限、重复键与每棵子树的资源预算。
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
        let mut keys: BTreeSet<Cow<'de, str>> = BTreeSet::new();
        while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
            if keys.len() >= MAX_OBJECT_MEMBERS {
                self.state.borrow_mut().budget_error = true;
                return Err(de::Error::custom("claims object member limit exceeded"));
            }
            if !keys.insert(key) {
                self.state.borrow_mut().budget_error = true;
                return Err(de::Error::custom("duplicate claims object key"));
            }
            map.next_value_seed(BudgetOnlySeed {
                depth: 1,
                state: self.state,
            })?;
        }
        Ok(())
    }
}

/// 冷路径根访问器：同时校验全部结构预算并捕获 6 个标准声明原文。
struct AuditRootVisitor<'a, 'de> {
    /// 共享预算状态与标准声明捕获槽。
    state: &'a RefCell<DecodeState<'de>>,
}

impl<'de> Visitor<'de> for AuditRootVisitor<'_, 'de> {
    type Value = ();

    /// 描述期望的根对象类型。
    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a bounded JWT claims object")
    }

    /// 完整扫描顶层键值对，校验成员数/重复键/子树预算并捕获标准声明。
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
        let mut keys: BTreeSet<Cow<'de, str>> = BTreeSet::new();
        while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
            if keys.len() >= MAX_OBJECT_MEMBERS {
                self.state.borrow_mut().budget_error = true;
                return Err(de::Error::custom("claims object member limit exceeded"));
            }
            let standard_field = StandardField::from_key(key.as_ref());
            if !keys.insert(key) {
                self.state.borrow_mut().budget_error = true;
                return Err(de::Error::custom("duplicate claims object key"));
            }
            if let Some(field) = standard_field {
                let raw = map.next_value::<&'de RawValue>()?;
                validate_raw_container_budget(raw, self.state)?;
                self.state.borrow_mut().record_standard(field, raw);
            } else {
                map.next_value_seed(BudgetOnlySeed {
                    depth: 1,
                    state: self.state,
                })?;
            }
        }
        Ok(())
    }
}

/// 若捕获的标准声明原文是 JSON 对象或数组，则在当前深度下检查其容器预算与重复键。
fn validate_raw_container_budget<'de, E: de::Error>(
    raw: &'de RawValue,
    state: &RefCell<DecodeState<'de>>,
) -> Result<(), E> {
    validate_raw_value_budget(raw, 1, state)
}

/// 顶层单遍反序列化器，强制根节点为 JSON object 并同步捕获标准声明与校验预算。
struct RootClaimsDeserializer<'a, 'de, D> {
    /// 底层 `serde_json` 反序列化器。
    inner: D,
    /// 共享预算与标准声明状态。
    state: &'a RefCell<DecodeState<'de>>,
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

/// 包装内层 `DeserializeSeed`，将底层 `Deserializer` 包入 [`BoundedDeserializer`]。
struct BoundedSeed<'a, 'de, S> {
    /// 目标值的反序列化种子。
    inner: S,
    /// 当前外层容器深度。
    depth: usize,
    /// 共享预算状态。
    state: &'a RefCell<DecodeState<'de>>,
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
struct BoundedDeserializer<'a, 'de, D> {
    /// 被包装的底层反序列化器。
    inner: D,
    /// 当前所处容器深度（根对象成员值为 1）。
    depth: usize,
    /// 共享预算状态。
    state: &'a RefCell<DecodeState<'de>>,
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
struct BoundedVisitor<'a, 'de, V> {
    /// 被包装的目标访问器。
    inner: V,
    /// 当前外层深度。
    depth: usize,
    /// 共享预算状态。
    state: &'a RefCell<DecodeState<'de>>,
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

/// 嵌套对象的 `MapAccess` 包装器，检查成员上限、重复键并透传深度到子值。
struct BoundedMapAccess<'a, 'de, M> {
    /// 底层 `MapAccess`。
    inner: M,
    /// 当前对象所处的容器深度。
    depth: usize,
    /// 共享预算状态。
    state: &'a RefCell<DecodeState<'de>>,
    /// 本层对象已出现的解码键集合。
    keys: BTreeSet<Cow<'de, str>>,
    /// 底层对象是否已消费完毕。
    exhausted: bool,
}

impl<'de, M: MapAccess<'de>> BoundedMapAccess<'_, 'de, M> {
    /// 消费并校验调用方未读取的剩余对象成员。
    fn drain_remaining(&mut self) -> Result<(), M::Error> {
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
struct BoundedSeqAccess<'a, 'de, A> {
    /// 底层 `SeqAccess`。
    inner: A,
    /// 当前数组所处的容器深度。
    depth: usize,
    /// 共享预算状态。
    state: &'a RefCell<DecodeState<'de>>,
    /// 已读取的元素计数。
    count: usize,
    /// 底层数组是否已消费完毕。
    exhausted: bool,
}

impl<'de, A: SeqAccess<'de>> BoundedSeqAccess<'_, 'de, A> {
    /// 消费并校验调用方未读取的剩余数组元素。
    fn drain_remaining(&mut self) -> Result<(), A::Error> {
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
struct BoundedEnumAccess<'a, 'de, A> {
    /// 底层 `EnumAccess`。
    inner: A,
    /// 当前外层容器深度。
    depth: usize,
    /// 共享预算状态。
    state: &'a RefCell<DecodeState<'de>>,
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
struct BoundedVariantAccess<'a, 'de, A> {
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

/// 在给定外层容器深度下，基于 `&RawValue` 真实首字节（`{` / `[`）校验任意子值的容器预算。
///
/// 借由原始 JSON 词法首字节区分真实容器与标量，彻底避免下游启用
/// `serde_json/arbitrary_precision` 后数字被合成 map 伪装成嵌套容器。
fn validate_raw_value_budget<'de, E: de::Error>(
    raw: &'de RawValue,
    depth: usize,
    state: &RefCell<DecodeState<'de>>,
) -> Result<(), E> {
    let trimmed = raw.get().trim_start();
    match trimmed.as_bytes().first() {
        Some(b'{') => {
            let mut sub = JsonDeserializer::from_str(trimmed);
            sub.deserialize_map(BudgetOnlySeed { depth, state })
                .and_then(|()| sub.end())
                .map_err(|_| {
                    state.borrow_mut().budget_error = true;
                    de::Error::custom("invalid object in claims")
                })
        }
        Some(b'[') => {
            let mut sub = JsonDeserializer::from_str(trimmed);
            sub.deserialize_seq(BudgetOnlySeed { depth, state })
                .and_then(|()| sub.end())
                .map_err(|_| {
                    state.borrow_mut().budget_error = true;
                    de::Error::custom("invalid array in claims")
                })
        }
        _ => Ok(()),
    }
}

/// 零值分配的子树预算扫描种子，用于 `preflight_claims` 与被调用方忽略的未知字段校验。
struct BudgetOnlySeed<'a, 'de> {
    /// 当前已打开容器深度。
    depth: usize,
    /// 共享预算状态。
    state: &'a RefCell<DecodeState<'de>>,
}

impl<'de> DeserializeSeed<'de> for BudgetOnlySeed<'_, 'de> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        let raw = <&'de RawValue as de::Deserialize>::deserialize(deserializer)?;
        validate_raw_value_budget(raw, self.depth, self.state)
    }
}

impl<'de> Visitor<'de> for BudgetOnlySeed<'_, 'de> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("bounded JSON claims value")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
        let next_depth = self.depth + 1;
        if next_depth > MAX_CLAIMS_DEPTH {
            self.state.borrow_mut().budget_error = true;
            return Err(de::Error::custom("claims container depth limit exceeded"));
        }
        let mut keys: BTreeSet<Cow<'de, str>> = BTreeSet::new();
        while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
            if keys.len() >= MAX_OBJECT_MEMBERS {
                self.state.borrow_mut().budget_error = true;
                return Err(de::Error::custom("claims object member limit exceeded"));
            }
            if !keys.insert(key) {
                self.state.borrow_mut().budget_error = true;
                return Err(de::Error::custom("duplicate claims object key"));
            }
            map.next_value_seed(BudgetOnlySeed {
                depth: next_depth,
                state: self.state,
            })?;
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<(), A::Error> {
        let next_depth = self.depth + 1;
        if next_depth > MAX_CLAIMS_DEPTH {
            self.state.borrow_mut().budget_error = true;
            return Err(de::Error::custom("claims container depth limit exceeded"));
        }
        let mut count = 0usize;
        while sequence
            .next_element_seed(BudgetOnlySeed {
                depth: next_depth,
                state: self.state,
            })?
            .is_some()
        {
            count += 1;
            if count > MAX_ARRAY_ELEMENTS {
                self.state.borrow_mut().budget_error = true;
                return Err(de::Error::custom("claims array element limit exceeded"));
            }
        }
        Ok(())
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_i128<E>(self, _: i128) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u128<E>(self, _: u128) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
}

/// 将已解码的 JSON 对象键（`Cow<'de, str>`）重放给目标键 `DeserializeSeed` 的轻量反序列化器。
///
/// 优先保留零拷贝借用（`visit_borrowed_str`），并兼容 `serde_json` 对整数/布尔/枚举键的解析语义。
struct JsonKeyDeserializer<'a, 'de, E> {
    /// 已解码并完成去重检查的键名引用。
    key: &'a Cow<'de, str>,
    /// 关联的底层反序列化错误类型标记。
    marker: PhantomData<fn() -> E>,
}

impl<'a, 'de, E> JsonKeyDeserializer<'a, 'de, E> {
    /// 构造指向已解码键名的轻量反序列化器。
    fn new(key: &'a Cow<'de, str>) -> Self {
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

/// 依次校验已捕获的 6 个标准声明（`exp`/`nbf`/`iat`/`aud`/`iss`/`sub`）。
fn validate_standard_claims(
    claims: &StandardClaims<'_>,
    validation: &JwtValidation,
    now: Option<u64>,
) -> Result<(), JwtError> {
    // 1. `exp`：存在时必须为非负整数；开启时间比较时要求 `exp + leeway >= now`。
    let exp = match claims.exp {
        None if validation.require_exp => {
            return Err(JwtError::MissingRequiredClaim { claim: "exp" });
        }
        None => None,
        Some(value) => Some(numeric_date(value, "exp")?),
    };
    if validation.validate_exp
        && let Some(exp) = exp
    {
        let now = now.ok_or(JwtError::InvalidClaim { claim: "exp" })?;
        let latest = exp
            .checked_add(validation.leeway)
            .ok_or(JwtError::InvalidClaim { claim: "exp" })?;
        if latest < now {
            return Err(JwtError::InvalidClaim { claim: "exp" });
        }
    }

    // 2. `nbf`：存在时必须为非负整数；开启时间比较时要求 `nbf <= now + leeway`。
    let nbf = match claims.nbf {
        None if validation.require_nbf => {
            return Err(JwtError::MissingRequiredClaim { claim: "nbf" });
        }
        None => None,
        Some(value) => Some(numeric_date(value, "nbf")?),
    };
    if validation.validate_nbf
        && let Some(nbf) = nbf
    {
        let now = now.ok_or(JwtError::InvalidClaim { claim: "nbf" })?;
        let earliest = now
            .checked_add(validation.leeway)
            .ok_or(JwtError::InvalidClaim { claim: "nbf" })?;
        if nbf > earliest {
            return Err(JwtError::InvalidClaim { claim: "nbf" });
        }
    }

    // 3. `iat`：存在时必须为非负整数；开启时间比较时要求 `iat <= now + leeway`。
    let iat = match claims.iat {
        None if validation.require_iat => {
            return Err(JwtError::MissingRequiredClaim { claim: "iat" });
        }
        None => None,
        Some(value) => Some(numeric_date(value, "iat")?),
    };
    if validation.validate_iat
        && let Some(iat) = iat
    {
        let now = now.ok_or(JwtError::InvalidClaim { claim: "iat" })?;
        let latest_issued = now
            .checked_add(validation.leeway)
            .ok_or(JwtError::InvalidClaim { claim: "iat" })?;
        if iat > latest_issued {
            return Err(JwtError::InvalidClaim { claim: "iat" });
        }
    }

    // 4. `aud`：支持非空字符串或非空字符串数组，流式校验全部元素并至少命中允许列表一项。
    match claims.aud {
        None if validation.require_aud => {
            return Err(JwtError::MissingRequiredClaim { claim: "aud" });
        }
        None => {}
        Some(value) => validate_audience(value, validation.audience.as_deref())?,
    }

    // 5. `iss`：仅接受单个非空字符串，配置了允许列表时须精确命中。
    let issuer = match claims.iss {
        None if validation.require_iss => {
            return Err(JwtError::MissingRequiredClaim { claim: "iss" });
        }
        None => None,
        Some(value) => Some(string_claim(value, "iss")?),
    };
    if let (Some(issuer), Some(expected)) = (issuer, &validation.issuers)
        && !expected.iter().any(|allowed| allowed == issuer.as_ref())
    {
        return Err(JwtError::InvalidClaim { claim: "iss" });
    }

    // 6. `sub`：仅接受单个非空字符串，配置了期望主体时须精确相等。
    let subject = match claims.sub {
        None if validation.require_sub => {
            return Err(JwtError::MissingRequiredClaim { claim: "sub" });
        }
        None => None,
        Some(value) => Some(string_claim(value, "sub")?),
    };
    if let (Some(subject), Some(expected)) = (subject, validation.subject.as_deref())
        && subject.as_ref() != expected
    {
        return Err(JwtError::InvalidClaim { claim: "sub" });
    }

    Ok(())
}

/// 将原始 JSON 数字严格解析为 `u64` NumericDate，拒绝小数、指数、负数及超出 `u64` 的宽整数。
fn numeric_date(value: &RawValue, claim: &'static str) -> Result<u64, JwtError> {
    serde_json::from_str(value.get()).map_err(|_| JwtError::InvalidClaim { claim })
}

/// 判断解码后的标准字符串声明是否非空、不超过 4 KiB 且不含 Unicode 控制字符。
fn is_valid_claim_string(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CLAIM_STRING_BYTES
        && !value.chars().any(char::is_control)
}

/// 解码单个标准字符串声明并校验长度与控制字符约束。
fn string_claim<'de>(value: &'de RawValue, claim: &'static str) -> Result<Cow<'de, str>, JwtError> {
    let BorrowedStr(string) =
        serde_json::from_str(value.get()).map_err(|_| JwtError::InvalidClaim { claim })?;
    if !is_valid_claim_string(&string) {
        return Err(JwtError::InvalidClaim { claim });
    }
    Ok(string)
}

/// 流式校验 `aud` 数组元素的访问器，无中间 `Vec` 分配且确保检查全部元素。
struct AudienceSeqVisitor<'a> {
    /// 可选的受众允许列表；为 `None` 时仅校验数组及元素合法性。
    expected: Option<&'a [String]>,
}

impl<'de> Visitor<'de> for AudienceSeqVisitor<'_> {
    type Value = bool;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a non-empty JWT audience array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<Self::Value, A::Error> {
        let mut count = 0usize;
        let mut matched = false;
        while let Some(BorrowedStr(item)) = sequence.next_element::<BorrowedStr<'de>>()? {
            count += 1;
            if count > MAX_ALLOWLIST_ITEMS || !is_valid_claim_string(&item) {
                return Err(de::Error::custom("invalid JWT audience element"));
            }
            if let Some(expected) = self.expected
                && !matched
                && expected.iter().any(|allowed| allowed == item.as_ref())
            {
                matched = true;
            }
        }
        if count == 0 {
            return Err(de::Error::custom("empty JWT audience array"));
        }
        Ok(matched)
    }
}

/// 校验单字符串或字符串数组形式的 `aud` 声明。
fn validate_audience(value: &RawValue, expected: Option<&[String]>) -> Result<(), JwtError> {
    let trimmed = value.get().trim_start();
    if !trimmed.starts_with('[') {
        let audience = string_claim(value, "aud")?;
        if let Some(expected) = expected
            && !expected.iter().any(|allowed| allowed == audience.as_ref())
        {
            return Err(JwtError::InvalidClaim { claim: "aud" });
        }
        return Ok(());
    }
    let mut deserializer = JsonDeserializer::from_str(trimmed);
    let matched = deserializer
        .deserialize_seq(AudienceSeqVisitor { expected })
        .and_then(|matched| deserializer.end().map(|()| matched))
        .map_err(|_| JwtError::InvalidClaim { claim: "aud" })?;
    if expected.is_some() && !matched {
        return Err(JwtError::InvalidClaim { claim: "aud" });
    }
    Ok(())
}
