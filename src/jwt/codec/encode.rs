use std::io;

use jsonwebtoken::crypto as jwt_crypto;
use serde::Serialize;
use serde_json::Serializer as JsonSerializer;

use super::super::claims::{self, MAX_CLAIMS_BYTES};
use super::{JwtCodec, MAX_TOKEN_BYTES, ensure_crypto_provider, error_map};
use crate::jwt::JwtError;

/// 无填充 Base64URL 编码字母表，用于直接拼装紧凑 JWS 签名输入。
const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

impl JwtCodec {
    /// 用固定算法签发泛型 claims。
    ///
    /// claims 必须是受限 JSON object：序列化结果最多 32 KiB，并经过重复键、深度、成员和数组
    /// 预算预检；生成的 token 最多 64 KiB。未配置 signing key 时返回
    /// [`JwtError::MissingSigningKey`]。返回的 token 不是加密内容，调用方不得在日志或错误中记录
    /// 其中的敏感 claims。签发时无法确定加密 provider 则返回 `InvalidConfig { field: "crypto_provider" }`。
    pub fn encode<T: Serialize>(&self, claims: &T) -> Result<String, JwtError> {
        // 没有签名密钥时直接返回，避免执行调用方的序列化逻辑。
        let signing_key = self
            .signing_key
            .as_ref()
            .ok_or(JwtError::MissingSigningKey)?;
        let mut writer = BoundedJsonWriter::new(MAX_CLAIMS_BYTES);
        let serialization_result = {
            let mut serializer = JsonSerializer::new(&mut writer);
            claims.serialize(&mut serializer)
        };
        if serialization_result.is_err() {
            if writer.overflowed {
                return Err(JwtError::ClaimsTooLarge {
                    length: writer.bytes.len(),
                    limit: MAX_CLAIMS_BYTES,
                });
            }
            return Err(JwtError::InvalidToken { segment: "claims" });
        }
        // 结构和资源预算直接检查待签发的 JSON 原文，随后直接拼接 Base64URL 签名输入，免去二次 JSON 解析与重序列化。
        let serialized = writer.bytes;
        claims::preflight_claims(&serialized)?;
        ensure_crypto_provider()?;

        let encoded_header = self.algorithm.encoded_header();
        let encoded_payload_len = base64url_encoded_len(serialized.len());
        let mut token = String::with_capacity(
            encoded_header
                .len()
                .saturating_add(1)
                .saturating_add(encoded_payload_len)
                .saturating_add(96),
        );
        token.push_str(encoded_header);
        token.push('.');
        push_base64url(&mut token, &serialized);

        let signature = jwt_crypto::sign(
            token.as_bytes(),
            signing_key.backend(),
            self.algorithm.backend(),
        )
        .map_err(|error| error_map::map_encode_error(&error))?;
        let total_len = token
            .len()
            .saturating_add(1)
            .saturating_add(signature.len());
        if total_len > MAX_TOKEN_BYTES {
            return Err(JwtError::TokenTooLarge {
                length: total_len,
                limit: MAX_TOKEN_BYTES,
            });
        }
        token.push('.');
        token.push_str(&signature);
        Ok(token)
    }
}

/// 计算无填充 Base64URL 编码后的精确字节长度。
const fn base64url_encoded_len(input_len: usize) -> usize {
    let full_groups = input_len / 3;
    let rem = input_len % 3;
    let tail = match rem {
        0 => 0,
        1 => 2,
        _ => 3,
    };
    full_groups * 4 + tail
}

/// 将原始字节直接编码为无填充 Base64URL 并追加至目标字符串。
pub(super) fn push_base64url(out: &mut String, input: &[u8]) {
    let (chunks, rem) = input.as_chunks::<3>();
    for &[b0, b1, b2] in chunks {
        let block = [
            BASE64URL_ALPHABET[(b0 >> 2) as usize],
            BASE64URL_ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize],
            BASE64URL_ALPHABET[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize],
            BASE64URL_ALPHABET[(b2 & 0x3f) as usize],
        ];
        // 字母表全为 ASCII，安全转换为 &str 一次写入 4 字节。
        let text = core::str::from_utf8(&block).expect("base64url alphabet is ASCII");
        out.push_str(text);
    }
    match rem {
        [b0] => {
            let block = [
                BASE64URL_ALPHABET[(b0 >> 2) as usize],
                BASE64URL_ALPHABET[((b0 & 0x03) << 4) as usize],
            ];
            let text = core::str::from_utf8(&block).expect("base64url alphabet is ASCII");
            out.push_str(text);
        }
        [b0, b1] => {
            let block = [
                BASE64URL_ALPHABET[(b0 >> 2) as usize],
                BASE64URL_ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize],
                BASE64URL_ALPHABET[((b1 & 0x0f) << 2) as usize],
            ];
            let text = core::str::from_utf8(&block).expect("base64url alphabet is ASCII");
            out.push_str(text);
        }
        _ => {}
    }
}

/// 捕获调用方一次序列化的原文，并为超限错误保留至多一个额外字节。
struct BoundedJsonWriter {
    /// 实际捕获的 JSON 字节，长度至多为 limit + 1。
    bytes: Vec<u8>,
    /// 可签发的最大字节数。
    limit: usize,
    /// 区分容量超限与调用方序列化错误，不向外传递原始错误。
    overflowed: bool,
}

impl BoundedJsonWriter {
    /// 按需扩容，小 claims 无需预留整个预算。
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(limit.min(1024)),
            limit,
            overflowed: false,
        }
    }
}

impl io::Write for BoundedJsonWriter {
    /// 写入预算内的片段，超限时留下长度证据并终止序列化。
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let capture_limit = self.limit.saturating_add(1);
        let remaining = capture_limit.saturating_sub(self.bytes.len());
        if bytes.len() > remaining {
            self.bytes.extend_from_slice(&bytes[..remaining]);
            self.overflowed = true;
            return Err(io::Error::other("bounded JSON writer limit exceeded"));
        }
        self.bytes.extend_from_slice(bytes);
        if self.bytes.len() > self.limit {
            self.overflowed = true;
            return Err(io::Error::other("bounded JSON writer limit exceeded"));
        }
        Ok(bytes.len())
    }

    /// 字节已直接写入内存，无待刷新的数据。
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
