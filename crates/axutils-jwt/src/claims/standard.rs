//! 6 项 JWT 标准声明（`exp`/`nbf`/`iat`/`aud`/`iss`/`sub`）的捕获结构与语义校验。

use std::{borrow::Cow, fmt};

use serde::de::{self, Deserializer as _, SeqAccess, Visitor};
use serde_json::{Deserializer as JsonDeserializer, value::RawValue};

use crate::{
    config::{JwtValidation, MAX_ALLOWLIST_ITEMS, MAX_CLAIM_STRING_BYTES},
    error::JwtError,
    header::BorrowedStr,
};

/// 顶层载荷中需要校验的 6 个标准声明原文借用切片，保留原始数字与显式 `null` 以精确分类错误。
#[derive(Default)]
pub(super) struct StandardClaims<'de> {
    /// `exp` 过期时间声明原文。
    pub(super) exp: Option<&'de RawValue>,
    /// `nbf` 生效时间声明原文。
    pub(super) nbf: Option<&'de RawValue>,
    /// `iat` 签发时间声明原文。
    pub(super) iat: Option<&'de RawValue>,
    /// `aud` 受众声明原文。
    pub(super) aud: Option<&'de RawValue>,
    /// `iss` 签发方声明原文。
    pub(super) iss: Option<&'de RawValue>,
    /// `sub` 主体声明原文。
    pub(super) sub: Option<&'de RawValue>,
}

/// 识别到的顶层标准声明键枚举。
#[derive(Clone, Copy)]
pub(super) enum StandardField {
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
    pub(super) fn from_key(key: &str) -> Option<Self> {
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

/// 依次校验已捕获的 6 个标准声明（`exp`/`nbf`/`iat`/`aud`/`iss`/`sub`）。
pub(super) fn validate_standard_claims(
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
