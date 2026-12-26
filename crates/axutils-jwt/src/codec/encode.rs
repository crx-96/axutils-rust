//! JWS 签发实现：有界单次 JSON 序列化、预算预检与统一 `axutils-codec` Base64URL 编码。

use std::io;

use axutils_codec::base64::{self, Base64Options};
use axutils_core::telemetry::{maybe_start_timer, record_operation_event};
use jsonwebtoken::crypto as jwt_crypto;
use serde::Serialize;
use serde_json::Serializer as JsonSerializer;

use super::{JwtCodec, MAX_TOKEN_BYTES, ensure_crypto_provider, error_map};
use crate::{
    claims::{self, MAX_CLAIMS_BYTES},
    error::JwtError,
};

impl JwtCodec {
    /// 使用固定算法签发泛型 claims，生成紧凑 JWS 字符串（`<header>.<payload>.<signature>`）。
    ///
    /// claims 必须序列化为受限 JSON 对象：序列化字节数不超过 32 KiB，并通过容器深度（32 层）、
    /// 对象成员数（256）、数组元素数（256）与重复键预检；最终完整令牌不超过 64 KiB。
    /// 返回的 JWS 令牌仅防篡改不加密，调用方不得在日志或错误中输出令牌或敏感 claims。
    ///
    /// # Errors
    ///
    /// - 未配置签名密钥返回 [`JwtError::MissingSigningKey`]；
    /// - claims 超过 32 KiB 返回 [`JwtError::ClaimsTooLarge`]；
    /// - claims 非 JSON 对象、含重复键、超深度/预算或序列化失败返回 [`JwtError::InvalidToken`]；
    /// - 加密提供者未就绪返回 [`JwtError::InvalidConfig`]；
    /// - 底层私钥格式无效返回 [`JwtError::UnsupportedKeyFormat`]；
    /// - 最终令牌超过 64 KiB 返回 [`JwtError::TokenTooLarge`]。
    pub fn encode<T: Serialize>(&self, claims: &T) -> Result<String, JwtError> {
        let started = maybe_start_timer!("axutils::jwt");
        let result = self.encode_inner(claims);
        record_operation_event!("axutils::jwt", "encode", &result, started);
        result
    }

    /// 签发核心流程，与观测包装解耦以便清晰维护返回路径。
    fn encode_inner<T: Serialize>(&self, claims: &T) -> Result<String, JwtError> {
        // 未配置签名密钥时立即失败，避免无意义地执行调用方序列化逻辑。
        let signing_key = self
            .inner
            .signing_key
            .as_ref()
            .ok_or(JwtError::MissingSigningKey)?;

        // 仅序列化一次 claims 到受限缓冲区，超出 32 KiB 立即中断。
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

        // 对待签发 JSON 原文做结构预算与重复键预检，随后直接拼接 Base64URL 签名输入。
        let serialized = writer.bytes;
        claims::preflight_claims(&serialized)?;
        ensure_crypto_provider()?;

        let encoded_header = self.inner.algorithm.encoded_header();
        let encoded_payload = base64::encode(&serialized, Base64Options::URL_SAFE_NO_PAD)
            .map_err(|_| JwtError::InvalidToken { segment: "encode" })?;

        let mut token = String::with_capacity(
            encoded_header
                .len()
                .saturating_add(1)
                .saturating_add(encoded_payload.len())
                .saturating_add(96),
        );
        token.push_str(encoded_header);
        token.push('.');
        token.push_str(&encoded_payload);

        let signature = jwt_crypto::sign(
            token.as_bytes(),
            signing_key.backend(),
            self.inner.algorithm.backend(),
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

/// 捕获单次 JSON 序列化的受限写入器，超限时最多额外保留 1 字节作为超限证据并立即终止。
struct BoundedJsonWriter {
    /// 已捕获的 JSON 字节缓冲区，长度上限为 `limit + 1`。
    bytes: Vec<u8>,
    /// 允许签发的最大 claims 字节预算。
    limit: usize,
    /// 标记是否因超出预算而中止写入，用于区分预算超限与调用方自定义序列化错误。
    overflowed: bool,
}

impl BoundedJsonWriter {
    /// 按需扩容初始化写入器，避免为小 claims 一次性预留整个 32 KiB 预算。
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(limit.min(1024)),
            limit,
            overflowed: false,
        }
    }
}

impl io::Write for BoundedJsonWriter {
    /// 写入预算内字节；超出上限时标记 `overflowed` 并返回 I/O 错误终止序列化。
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

    /// 内存写入无需额外刷新动作。
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
