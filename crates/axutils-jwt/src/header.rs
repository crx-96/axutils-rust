//! JWS Header 解码、字节上限与严格字段/算法白名单校验。
//!
//! 本模块复用 [`axutils_codec::base64`] 执行无填充 Base64URL 解码，并在解码前严格限制
//! Header 编码段字节上限为 1 KiB；仅允许无重复的 `alg` 与 `typ` 字段，且 `typ` 必须为
//! `"JWT"`、`alg` 必须与编解码器绑定的固定算法精确一致。

use std::{borrow::Cow, fmt};

use axutils_codec::base64::{self, Base64Options};
use serde::de::{self, Deserialize, Deserializer as _, MapAccess, Visitor};
use serde_json::Deserializer as JsonDeserializer;

use crate::{algorithm::JwtAlgorithm, error::JwtError};

/// 紧凑 JWS Header Base64URL 编码段的最大允许字节数（1 KiB）。
pub(crate) const MAX_HEADER_BYTES: usize = 1024;

/// 优先零拷贝借用无转义 JSON 字符串，仅在存在 JSON 转义时分配拥有型 `String`。
pub(crate) struct BorrowedStr<'de>(pub(crate) Cow<'de, str>);

impl<'de> Deserialize<'de> for BorrowedStr<'de> {
    /// 反序列化 JSON 字符串并尽可能保留指向原始切片的借用。
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        /// 区分借用与拥有型字符串的内部访问器。
        struct BorrowedStrVisitor;

        impl<'de> Visitor<'de> for BorrowedStrVisitor {
            type Value = BorrowedStr<'de>;

            /// 描述期望的 JSON 字符串类型，不含任何运行时输入。
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON string")
            }

            /// 零拷贝借用无转义的原始输入切片。
            fn visit_borrowed_str<E: de::Error>(self, value: &'de str) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Borrowed(value)))
            }

            /// 存在转义时复制解码后的临时切片。
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Owned(value.to_owned())))
            }

            /// 接管解码器已分配的拥有型字符串。
            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Owned(value)))
            }
        }

        deserializer.deserialize_str(BorrowedStrVisitor)
    }
}

/// 校验并解码紧凑 JWS Header 段，在验签前确认长度上限、编码、JSON 语法与算法白名单。
///
/// 执行顺序：
/// 1. 检查编码段字节长度 `<= 1 KiB`；
/// 2. 通过 `axutils-codec` 执行严格无填充 Base64URL 解码；
/// 3. 严格解析为仅包含无重复 `alg` / `typ` 字符串字段的 JSON 对象且无尾随内容；
/// 4. 校验 `typ == "JWT"` 且 `alg == expected_algorithm.as_str()`。
pub(crate) fn validate_header_segment(
    encoded: &str,
    expected_algorithm: JwtAlgorithm,
) -> Result<(), JwtError> {
    if encoded.len() > MAX_HEADER_BYTES {
        return Err(JwtError::InvalidHeader { field: "size" });
    }
    let decoded = base64::decode(encoded, Base64Options::URL_SAFE_NO_PAD)
        .map_err(|_| JwtError::InvalidHeader { field: "base64" })?;

    let mut deserializer = JsonDeserializer::from_slice(&decoded);
    let header = deserializer
        .deserialize_any(HeaderVisitor)
        .map_err(|_| JwtError::InvalidHeader { field: "json" })?;
    deserializer
        .end()
        .map_err(|_| JwtError::InvalidHeader { field: "trailing" })?;

    if header.typ.as_deref() != Some("JWT") {
        return Err(JwtError::InvalidHeader { field: "typ" });
    }
    if header.alg.as_deref() != Some(expected_algorithm.as_str()) {
        return Err(JwtError::InvalidHeader { field: "alg" });
    }
    Ok(())
}

/// 暂存 JWS Header 中允许的两个字段值，常规无转义输入下零堆分配。
struct HeaderFields<'de> {
    /// Header 中解析出的 `alg` 算法名。
    alg: Option<Cow<'de, str>>,
    /// Header 中解析出的 `typ` 令牌类型。
    typ: Option<Cow<'de, str>>,
}

/// 严格解析仅含无重复 `alg` 与 `typ` 字段的 JWS Header JSON 对象。
struct HeaderVisitor;

impl<'de> Visitor<'de> for HeaderVisitor {
    type Value = HeaderFields<'de>;

    /// 描述期望的 Header 对象结构。
    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JWT header object")
    }

    /// 拒绝重复键、非字符串值以及除 `alg`/`typ` 之外的任何扩展字段（如 `kid`/`jku`/`crit`）。
    fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
    where
        M: MapAccess<'de>,
    {
        let mut header = HeaderFields {
            alg: None,
            typ: None,
        };
        while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
            match key.as_ref() {
                "alg" => {
                    if header.alg.is_some() {
                        return Err(de::Error::custom("duplicate JWT header field"));
                    }
                    header.alg = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                }
                "typ" => {
                    if header.typ.is_some() {
                        return Err(de::Error::custom("duplicate JWT header field"));
                    }
                    header.typ = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                }
                _ => return Err(de::Error::custom("unsupported JWT header field")),
            }
        }
        Ok(header)
    }
}
