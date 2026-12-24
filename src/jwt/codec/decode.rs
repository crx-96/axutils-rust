use jsonwebtoken::crypto as jwt_crypto;
use serde::de::DeserializeOwned;

use super::super::{claims, clock, header};
use super::{JwtCodec, MAX_TOKEN_BYTES, ensure_crypto_provider, error_map};
use crate::jwt::JwtError;

impl JwtCodec {
    /// 验证固定算法签名并反序列化已验证的 claims。
    ///
    /// 执行顺序固定为 token/Header/claims 预检、签名验证、标准 claims 检查和泛型反序列化。
    /// token 最多 64 KiB；未配置 verification key 时返回
    /// [`JwtError::MissingVerificationKey`]。启用 `exp` 或 `nbf` 校验时使用当前系统 Unix 时钟，
    /// 本 API 不提供时钟注入。验签时无法确定加密 provider 则返回 `InvalidConfig { field: "crypto_provider" }`。
    pub fn decode<T: DeserializeOwned>(&self, token: &str) -> Result<T, JwtError> {
        self.decode_inner(token, None)
    }

    /// 用确定的 Unix 时间测试时间边界，验签与解析和公开路径共用。
    #[cfg(test)]
    pub(crate) fn decode_at<T: DeserializeOwned>(
        &self,
        token: &str,
        now: u64,
    ) -> Result<T, JwtError> {
        self.decode_inner(token, Some(now))
    }

    /// 先约束未验证输入，随后验证签名和标准项，最后才执行调用方的反序列化。
    fn decode_inner<T: DeserializeOwned>(
        &self,
        token: &str,
        fixed_now: Option<u64>,
    ) -> Result<T, JwtError> {
        if token.len() > MAX_TOKEN_BYTES {
            return Err(JwtError::TokenTooLarge {
                length: token.len(),
                limit: MAX_TOKEN_BYTES,
            });
        }
        // 三个段必须完整；先拒绝结构、编码或资源预算不合法的输入。
        let mut parts = token.split('.');
        let header = parts
            .next()
            .ok_or(JwtError::InvalidHeader { field: "segments" })?;
        let payload = parts
            .next()
            .ok_or(JwtError::InvalidHeader { field: "segments" })?;
        let signature = parts
            .next()
            .ok_or(JwtError::InvalidHeader { field: "segments" })?;
        if parts.next().is_some() {
            return Err(JwtError::InvalidHeader { field: "segments" });
        }
        if header.is_empty() {
            return Err(JwtError::InvalidHeader { field: "missing" });
        }
        if payload.is_empty() || signature.is_empty() {
            return Err(JwtError::InvalidHeader { field: "segments" });
        }

        header::validate_header_segment(header, self.algorithm)?;
        let decoded_payload = claims::decode_payload(payload)?;
        claims::preflight_claims(&decoded_payload)?;

        // 直接调用固定算法底层验签，省去后端二次拆分、重复 Base64 解码与丢弃式 JSON 解析。
        let verification_key = self
            .verification_key
            .as_ref()
            .ok_or(JwtError::MissingVerificationKey)?;
        let algorithm = self.algorithm.backend();
        // 公钥格式只取决于实例配置；后续 token 复用结果，各自仍须通过签名验证。
        (*self
            .verification_key_format
            .get_or_init(|| verification_key.validate_for_decode(algorithm)))?;

        ensure_crypto_provider()?;
        let signing_input = &token[..header.len() + 1 + payload.len()];
        let verified = jwt_crypto::verify(
            signature,
            signing_input.as_bytes(),
            verification_key.backend(),
            algorithm,
        )
        .map_err(|error| error_map::map_decode_error(&error, verification_key.family()))?;
        if !verified {
            return Err(JwtError::InvalidToken { segment: "token" });
        }

        let now = if self.validation.validate_exp || self.validation.validate_nbf {
            Some(match fixed_now {
                Some(now) => now,
                None => clock::now_seconds()?,
            })
        } else {
            None
        };
        claims::validate_standard_claims(&decoded_payload, &self.validation, now)?;
        // 验签和标准项检查均已成功，按目标类型读取同一 payload 的原始数字。
        serde_json::from_slice(&decoded_payload)
            .map_err(|_| JwtError::InvalidToken { segment: "claims" })
    }
}
