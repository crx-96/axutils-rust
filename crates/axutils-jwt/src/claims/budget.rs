//! JWT 载荷的常数空间深度预扫与零值分配结构预算访问器。

use std::{borrow::Cow, cell::RefCell, collections::BTreeSet, fmt};

use serde::de::{self, DeserializeSeed, Deserializer as _, MapAccess, SeqAccess, Visitor};
use serde_json::{Deserializer as JsonDeserializer, value::RawValue};

use super::{
    DecodeState, MAX_ARRAY_ELEMENTS, MAX_CLAIMS_DEPTH, MAX_OBJECT_MEMBERS, standard::StandardField,
};
use crate::{error::JwtError, header::BorrowedStr};

/// 常数空间线性扫描 JSON 容器开闭符深度；完整语法与转义规则由后续 JSON 解析器验证。
pub(super) fn check_container_depth(payload: &[u8]) -> Result<(), JwtError> {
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

/// 仅执行结构与资源预算校验的根对象访问器（用于 `encode` 阶段的 `preflight_claims`）。
pub(super) struct BudgetOnlyRootVisitor<'a, 'de> {
    /// 共享预算状态引用。
    pub(super) state: &'a RefCell<DecodeState<'de>>,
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
pub(super) struct AuditRootVisitor<'a, 'de> {
    /// 共享预算状态与标准声明捕获槽。
    pub(super) state: &'a RefCell<DecodeState<'de>>,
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
pub(super) fn validate_raw_container_budget<'de, E: de::Error>(
    raw: &'de RawValue,
    state: &RefCell<DecodeState<'de>>,
) -> Result<(), E> {
    validate_raw_value_budget(raw, 1, state)
}

/// 在给定外层容器深度下，基于 `&RawValue` 真实首字节（`{` / `[`）校验任意子值的容器预算。
///
/// 借由原始 JSON 词法首字节区分真实容器与标量，彻底避免下游启用
/// `serde_json/arbitrary_precision` 后数字被合成 map 伪装成嵌套容器。
pub(super) fn validate_raw_value_budget<'de, E: de::Error>(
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
pub(super) struct BudgetOnlySeed<'a, 'de> {
    /// 当前已打开容器深度。
    pub(super) depth: usize,
    /// 共享预算状态。
    pub(super) state: &'a RefCell<DecodeState<'de>>,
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
