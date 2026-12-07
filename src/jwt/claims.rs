use std::{borrow::Cow, collections::BTreeSet, fmt};

use serde::de::{
    self, DeserializeSeed, Deserializer as _, IgnoredAny, MapAccess, SeqAccess, Visitor,
};
use serde_json::{Deserializer as JsonDeserializer, value::RawValue};

use super::config::{JwtValidation, MAX_ALLOWLIST_ITEMS, MAX_CLAIM_STRING_BYTES};
use super::{
    JwtError,
    header::{self, BorrowedStr},
};

/// Base64URL 解码后的 claims 字节上限。
pub(crate) const MAX_CLAIMS_BYTES: usize = 32 * 1024;
/// 包含根对象在内，同时打开的 JSON 容器上限。
const MAX_CLAIMS_DEPTH: usize = 32;
/// 每个 JSON 对象允许的成员数。
const MAX_OBJECT_MEMBERS: usize = 256;
/// 每个 JSON 数组允许的元素数。
const MAX_ARRAY_ELEMENTS: usize = 256;

/// 签发与验签共用的结构预检，检查完整 JSON 的语法、根类型、资源预算和重复键。
pub(crate) fn preflight_claims(payload: &[u8]) -> Result<(), JwtError> {
    if payload.len() > MAX_CLAIMS_BYTES {
        return Err(JwtError::InvalidToken {
            segment: "claims_size",
        });
    }
    // 先限制源文本中的容器深度，再允许 serde 递归。这样数字的内部表示不占用容器预算。
    check_container_depth(payload)?;
    let mut deserializer = JsonDeserializer::from_slice(payload);
    deserializer
        .deserialize_map(ClaimsVisitor)
        .and_then(|()| deserializer.end())
        .map_err(|_| JwtError::InvalidToken { segment: "claims" })
}

/// 常量空间扫描实际容器的开闭符；完整的分隔符匹配、转义和标量语法由 JSON 解析器检查。
fn check_container_depth(payload: &[u8]) -> Result<(), JwtError> {
    let mut depth = 0_usize;
    let mut in_string = false;
    let mut bytes = payload.iter();
    while let Some(byte) = bytes.next() {
        match byte {
            // 字符串内的反斜线连同下一字节消费，转义引号不会提前结束字符串。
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

/// 在原始深度已受限的前提下，校验各层的成员数、数组长度及解码后的键唯一性。
struct ClaimsVisitor;

impl<'de> DeserializeSeed<'de> for ClaimsVisitor {
    type Value = ();

    /// 子值可以是任意 JSON 类型，由后端负责完整解码和语法检查。
    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ClaimsVisitor {
    type Value = ();

    /// 仅提供结构描述，不在错误中暴露字段值。
    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("bounded JSON claims")
    }

    /// 分对象保存已解码的键，因此等价转义是重复键，不同对象内的同名字段相互独立。
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
        let mut keys: BTreeSet<Cow<'de, str>> = BTreeSet::new();
        while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
            if keys.len() >= MAX_OBJECT_MEMBERS {
                return Err(de::Error::custom("claims object member limit exceeded"));
            }
            if !keys.insert(key) {
                return Err(de::Error::custom("duplicate claims object key"));
            }
            map.next_value_seed(ClaimsVisitor)?;
        }
        Ok(())
    }

    /// 逐项检查子树及本数组长度，避免为数组内容构建中间值。
    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<(), A::Error> {
        let mut count = 0;
        while sequence.next_element_seed(ClaimsVisitor)?.is_some() {
            count += 1;
            if count > MAX_ARRAY_ELEMENTS {
                return Err(de::Error::custom("claims array element limit exceeded"));
            }
        }
        Ok(())
    }

    /// 接受已解析的布尔值。
    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    /// 接受已解析的有符号整数。
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    /// 接受已解析的无符号整数。
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    /// 接受已解析的浮点数。
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    /// 接受已校验编码和转义的字符串。
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    /// 接受 JSON null。
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
}

/// 解码 payload 段，编码错误保留独立于 JSON 语法错误的分类。
pub(crate) fn decode_payload(payload: &str) -> Result<Vec<u8>, JwtError> {
    header::decode_base64url(payload).ok_or(JwtError::InvalidToken {
        segment: "payload_base64",
    })
}

/// 顶层 payload 中仅需校验的 5 个标准声明原文切片，保留显式 `null` 与宽整数以精确分类错误。
#[derive(Default)]
struct StandardClaims<'de> {
    /// `exp` 过期时间声明原文。
    exp: Option<&'de RawValue>,
    /// `nbf` 生效时间声明原文。
    nbf: Option<&'de RawValue>,
    /// `aud` 受众声明原文。
    aud: Option<&'de RawValue>,
    /// `iss` 签发方声明原文。
    iss: Option<&'de RawValue>,
    /// `sub` 主体声明原文。
    sub: Option<&'de RawValue>,
}

/// 仅提取 5 个标准声明的顶层 JSON 访问器，跳过业务字段且避免为全部顶层键构建映射表。
struct StandardClaimsVisitor;

impl<'de> Visitor<'de> for StandardClaimsVisitor {
    type Value = StandardClaims<'de>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JWT claims object")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut claims = StandardClaims::default();
        while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
            match key.as_ref() {
                "exp" => claims.exp = Some(map.next_value::<&'de RawValue>()?),
                "nbf" => claims.nbf = Some(map.next_value::<&'de RawValue>()?),
                "aud" => claims.aud = Some(map.next_value::<&'de RawValue>()?),
                "iss" => claims.iss = Some(map.next_value::<&'de RawValue>()?),
                "sub" => claims.sub = Some(map.next_value::<&'de RawValue>()?),
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(claims)
    }
}

/// 从已验签、已预检的同一 payload 借用标准顶层字段原文，依次校验标准项。
pub(crate) fn validate_standard_claims(
    payload: &[u8],
    validation: &JwtValidation,
    now: Option<u64>,
) -> Result<(), JwtError> {
    // 键已在预检中排重，此处只捕获 5 个标准声明原文并跳过其他业务字段。
    let mut deserializer = JsonDeserializer::from_slice(payload);
    let claims = deserializer
        .deserialize_map(StandardClaimsVisitor)
        .and_then(|claims| deserializer.end().map(|()| claims))
        .map_err(|_| JwtError::InvalidToken { segment: "claims" })?;

    // 即使关闭时间比较，存在的 NumericDate 也必须具有非负整数类型。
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

    // 起效时间使用同一时钟和宽限期，边界加法溢出归入该声明错误。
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

    // audience 允许单个字符串或字符串数组，流式校验每项合法性并与配置至少匹配一项。
    match claims.aud {
        None if validation.require_aud => {
            return Err(JwtError::MissingRequiredClaim { claim: "aud" });
        }
        None => {}
        Some(value) => validate_audience(value, validation.audience.as_deref())?,
    }

    // issuer 和 subject 分别检查存在性、字符串约束与配置的精确匹配。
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

/// 从原始 JSON 数字读取 u64，不对小数、指数或超范围整数做舍入。
fn numeric_date(value: &RawValue, claim: &'static str) -> Result<u64, JwtError> {
    serde_json::from_str(value.get()).map_err(|_| JwtError::InvalidClaim { claim })
}

/// 检查解码后的标准字符串声明是否非空、未超 4 KiB 预算且不含控制字符。
fn is_valid_claim_string(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CLAIM_STRING_BYTES
        && !value.chars().any(char::is_control)
}

/// 解码标准字符串声明，优先借用无转义原文并在解码后检查字节预算与控制字符。
fn string_claim<'de>(value: &'de RawValue, claim: &'static str) -> Result<Cow<'de, str>, JwtError> {
    let BorrowedStr(string) =
        serde_json::from_str(value.get()).map_err(|_| JwtError::InvalidClaim { claim })?;
    if !is_valid_claim_string(&string) {
        return Err(JwtError::InvalidClaim { claim });
    }
    Ok(string)
}

/// 流式校验 `aud` 数组元素的访问器，必须检查全部元素合法性后再判断是否命中允许列表。
struct AudienceSeqVisitor<'a> {
    /// 可选的 audience 允许列表；为 `None` 时仅校验数组及元素自身合法性。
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

/// 校验 audience 的单字符串或数组两种形式，无中间 `Vec` 分配并维持完整元素校验。
fn validate_audience(value: &RawValue, expected: Option<&[String]>) -> Result<(), JwtError> {
    if !value.get().starts_with('[') {
        let audience = string_claim(value, "aud")?;
        if let Some(expected) = expected
            && !expected.iter().any(|allowed| allowed == audience.as_ref())
        {
            return Err(JwtError::InvalidClaim { claim: "aud" });
        }
        return Ok(());
    }
    // 结构预检已限制数组长度，这里流式校验数组元素并另行应用 audience 的更小上限。
    let mut deserializer = JsonDeserializer::from_str(value.get());
    let matched = deserializer
        .deserialize_seq(AudienceSeqVisitor { expected })
        .and_then(|matched| deserializer.end().map(|()| matched))
        .map_err(|_| JwtError::InvalidClaim { claim: "aud" })?;
    if expected.is_some() && !matched {
        return Err(JwtError::InvalidClaim { claim: "aud" });
    }
    Ok(())
}
