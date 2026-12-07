use std::{borrow::Cow, fmt};

use serde::de::{self, Deserialize, Deserializer as _, MapAccess, Visitor};
use serde_json::Deserializer as JsonDeserializer;

use super::{JwtAlgorithm, JwtError};

/// 优先零拷贝借用无转义 JSON 字符串，仅在存在 JSON 转义时分配拥有型 `String`。
pub(super) struct BorrowedStr<'de>(pub(super) Cow<'de, str>);

impl<'de> Deserialize<'de> for BorrowedStr<'de> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        struct BorrowedStrVisitor;

        impl<'de> Visitor<'de> for BorrowedStrVisitor {
            type Value = BorrowedStr<'de>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON string")
            }

            fn visit_borrowed_str<E: de::Error>(self, value: &'de str) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Borrowed(value)))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Owned(value.to_owned())))
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Owned(value)))
            }
        }

        deserializer.deserialize_str(BorrowedStrVisitor)
    }
}

/// 解码并校验 JWS Header 段：仅允许无重复的 `alg` 与 `typ` 且须精确匹配预期算法与 `"JWT"`。
pub(crate) fn validate_header_segment(
    encoded: &str,
    expected_algorithm: JwtAlgorithm,
) -> Result<(), JwtError> {
    let decoded = decode_base64url(encoded).ok_or(JwtError::InvalidHeader { field: "base64" })?;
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
    if header.alg.as_deref() != Some(expected_algorithm.name()) {
        return Err(JwtError::InvalidHeader { field: "alg" });
    }
    Ok(())
}

/// 暂存 JWS Header 中允许的两个字段值，常规无转义输入下零堆分配。
struct HeaderFields<'de> {
    /// 签名算法名称字段。
    alg: Option<Cow<'de, str>>,
    /// 令牌类型字段。
    typ: Option<Cow<'de, str>>,
}

/// 严格解析仅含 `alg` 与 `typ` 的 JWS Header JSON 对象。
struct HeaderVisitor;

impl<'de> Visitor<'de> for HeaderVisitor {
    type Value = HeaderFields<'de>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JWT header object")
    }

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

/// 严格解码无填充 Base64URL 片段，拒绝填充符 `=`、非法字符及非零尾随比特。
pub(crate) fn decode_base64url(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    let rem = bytes.len() % 4;
    if rem == 1 {
        return None;
    }

    let mut output = Vec::with_capacity(bytes.len() / 4 * 3 + rem.saturating_sub(1));
    let mut buffer = 0u32;
    let mut bits = 0u8;
    // 主循环仅接受 Base64URL 字符集，`=` 与空白等非法字节直接在分支中拒绝，无需前置全量扫描。
    for byte in bytes {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        } as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push(((buffer >> bits) & 0xff) as u8);
        }
        // `bits` 恒位于 `0..=6`，`bits == 0` 时 `(1 << 0) - 1 == 0` 自动归零。
        buffer &= (1 << bits) - 1;
    }
    if bits != 0 && buffer != 0 {
        return None;
    }
    Some(output)
}
