//! 已认证 JWT 载荷的 Base64URL 解码、单遍有界 JSON 反序列化与标准声明校验。
//!
//! 本模块实现两类路径：
//! - 签发预检（[`preflight_claims`]）：在服务端序列化后单遍检查字节上限（32 KiB）、
//!   容器深度（32 层）、对象成员数（256）、数组元素数（256）与重复键。
//! - 验签后单遍解码（[`decode_and_validate_claims`]）：**仅在密码学验签通过后调用**，
//!   在单次 `serde_json::Deserializer` 扫描中同步完成结构/资源预算检查、重复键拦截、
//!   6 个标准声明（`exp`/`nbf`/`iat`/`aud`/`iss`/`sub`）捕获以及调用方目标类型 `T` 的
//!   反序列化（将旧版 3 遍 JSON 解析压缩为 1 遍）。

use std::cell::RefCell;

use axutils_codec::base64::{self, Base64Options};
use serde::de::{DeserializeOwned, Deserializer as _};
use serde_json::{Deserializer as JsonDeserializer, value::RawValue};

use crate::{config::JwtValidation, error::JwtError};

mod access;
mod bounded;
mod budget;
mod root;
mod standard;

use budget::{AuditRootVisitor, BudgetOnlyRootVisitor, check_container_depth};
use root::RootClaimsDeserializer;
use standard::{StandardClaims, StandardField, validate_standard_claims};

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
