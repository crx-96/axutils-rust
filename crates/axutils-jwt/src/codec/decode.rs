//! 先验签、后单遍有界解码的 JWS 验证实现。
//!
//! 严格遵循安全执行顺序：
//! 1. 校验总令牌字节上限（`<= 64 KiB`）与紧凑三段结构；
//! 2. 校验 Header 字节上限（`<= 1 KiB`）、Base64URL、严格 JSON 与固定算法白名单；
//! 3. **立即执行密码学验签**（绝不先解码或解析未认证 payload）；
//! 4. 验签通过后解码已认证 payload，单遍执行带深度/成员/数组/重复键预算的 JSON
//!    反序列化、6 项标准声明校验与目标业务载荷解码。

use axutils_core::telemetry::{maybe_start_timer, record_operation_event};
use jsonwebtoken::crypto as jwt_crypto;
use serde::de::{DeserializeOwned, IgnoredAny};

use super::{JwtCodec, MAX_TOKEN_BYTES, ensure_crypto_provider, error_map};
use crate::{claims, clock::Clock, config::JwtValidation, error::JwtError, header};

impl JwtCodec {
    /// 使用编解码器绑定的 [`Clock`] 验证签名、校验标准声明并反序列化已认证 claims。
    ///
    /// # Errors
    ///
    /// - 令牌超过 64 KiB 返回 [`JwtError::TokenTooLarge`]；
    /// - 分段错误、Header 超过 1 KiB、Header 含非法/未知/重复字段或算法不匹配返回
    ///   [`JwtError::InvalidHeader`]；
    /// - 未配置验证密钥返回 [`JwtError::MissingVerificationKey`]；
    /// - 延迟校验的公钥格式非法返回 [`JwtError::UnsupportedKeyFormat`]；
    /// - 签名无效、已认证载荷 Base64/JSON 非法、超深度/成员/数组预算、含重复键或目标类型
    ///   不匹配返回 [`JwtError::InvalidToken`]；
    /// - 缺失必选标准声明返回 [`JwtError::MissingRequiredClaim`]；
    /// - 标准声明值非法、时钟错误或时间越界返回 [`JwtError::InvalidClaim`]。
    pub fn decode<T: DeserializeOwned>(&self, token: &str) -> Result<T, JwtError> {
        self.decode_with_clock(token, self.clock.as_ref())
    }

    /// 使用调用方本次传入的 [`Clock`] 验证签名并反序列化已认证 claims。
    ///
    /// 仅当验证规则启用了 `exp`、`nbf` 或 `iat` 时间比较时才会调用 `clock.now_seconds()`。
    ///
    /// # Errors
    ///
    /// 错误分类与 [`Self::decode`] 完全一致。
    pub fn decode_with_clock<T: DeserializeOwned, C: Clock + ?Sized>(
        &self,
        token: &str,
        clock: &C,
    ) -> Result<T, JwtError> {
        let started = maybe_start_timer!("axutils::jwt");
        let result = self.decode_inner(token, &self.inner.validation, || clock.now_seconds());
        record_operation_event!("axutils::jwt", "decode", &result, started);
        result
    }

    /// 使用确定性 Unix 秒级时间戳 `now_seconds` 验证签名并反序列化已认证 claims。
    ///
    /// 便于在测试或重放审计场景下精确验证 `exp` / `nbf` / `iat` 与 `leeway` 边界。
    ///
    /// # Errors
    ///
    /// 错误分类与 [`Self::decode`] 完全一致。
    pub fn decode_at<T: DeserializeOwned>(
        &self,
        token: &str,
        now_seconds: u64,
    ) -> Result<T, JwtError> {
        let started = maybe_start_timer!("axutils::jwt");
        let result = self.decode_inner(token, &self.inner.validation, || Ok(now_seconds));
        record_operation_event!("axutils::jwt", "decode", &result, started);
        result
    }

    /// 复用当前编解码器密钥与公钥格式缓存，按本次自定义 `validation` 规则验签并解码 claims。
    ///
    /// 适用于多路由/多租户共用同一 [`JwtCodec`] 实例（如通过全局槽共享）但要求不同
    /// `aud` / `iss` / `sub` / `leeway` 的场景，避免重复构建密钥。
    ///
    /// # Errors
    ///
    /// 错误分类与 [`Self::decode`] 完全一致。
    pub fn decode_with_validation<T: DeserializeOwned>(
        &self,
        token: &str,
        validation: &JwtValidation,
    ) -> Result<T, JwtError> {
        let started = maybe_start_timer!("axutils::jwt");
        let result = self.decode_inner(token, validation, || self.clock.now_seconds());
        record_operation_event!("axutils::jwt", "decode", &result, started);
        result
    }

    /// 使用确定性时间戳 `now_seconds` 与本次自定义 `validation` 规则验签并解码 claims。
    ///
    /// # Errors
    ///
    /// 错误分类与 [`Self::decode`] 完全一致。
    pub fn decode_at_with_validation<T: DeserializeOwned>(
        &self,
        token: &str,
        now_seconds: u64,
        validation: &JwtValidation,
    ) -> Result<T, JwtError> {
        let started = maybe_start_timer!("axutils::jwt");
        let result = self.decode_inner(token, validation, || Ok(now_seconds));
        record_operation_event!("axutils::jwt", "decode", &result, started);
        result
    }

    /// 仅执行签名与标准声明校验，不为业务载荷分配目标结构体。
    ///
    /// 内部以 [`IgnoredAny`] 单遍扫描已认证载荷，仍完整执行总长度、Header、深度/成员/数组
    /// 预算、重复键检测与标准声明校验，适合网关前置鉴权。
    ///
    /// # Errors
    ///
    /// 错误分类与 [`Self::decode`] 完全一致。
    pub fn verify(&self, token: &str) -> Result<(), JwtError> {
        self.decode::<IgnoredAny>(token).map(|_| ())
    }

    /// 使用确定性时间戳 `now_seconds` 仅执行签名与标准声明校验，不为业务载荷分配对象。
    ///
    /// # Errors
    ///
    /// 错误分类与 [`Self::decode`] 完全一致。
    pub fn verify_at(&self, token: &str, now_seconds: u64) -> Result<(), JwtError> {
        self.decode_at::<IgnoredAny>(token, now_seconds).map(|_| ())
    }

    /// 验签解码核心流程：严格保证在密码学验签通过前不触碰任何 payload 内容。
    fn decode_inner<T: DeserializeOwned, F>(
        &self,
        token: &str,
        validation: &JwtValidation,
        resolve_now: F,
    ) -> Result<T, JwtError>
    where
        F: FnOnce() -> Result<u64, JwtError>,
    {
        // 阶段 1：总长度上限与紧凑三段结构检查。
        if token.len() > MAX_TOKEN_BYTES {
            return Err(JwtError::TokenTooLarge {
                length: token.len(),
                limit: MAX_TOKEN_BYTES,
            });
        }
        let mut parts = token.split('.');
        let header_segment = parts
            .next()
            .ok_or(JwtError::InvalidHeader { field: "segments" })?;
        let payload_segment = parts
            .next()
            .ok_or(JwtError::InvalidHeader { field: "segments" })?;
        let signature_segment = parts
            .next()
            .ok_or(JwtError::InvalidHeader { field: "segments" })?;
        if parts.next().is_some() {
            return Err(JwtError::InvalidHeader { field: "segments" });
        }
        if header_segment.is_empty() {
            return Err(JwtError::InvalidHeader { field: "missing" });
        }
        if payload_segment.is_empty() || signature_segment.is_empty() {
            return Err(JwtError::InvalidHeader { field: "segments" });
        }

        // 阶段 2：校验 Header 1 KiB 字节上限、Base64URL、严格字段白名单与固定算法匹配。
        header::validate_header_segment(header_segment, self.inner.algorithm)?;

        // 阶段 3：立即执行密码学验签；未验签前绝不对 payload 做 Base64 解码或 JSON 解析。
        let verification_key = self
            .inner
            .verification_key
            .as_ref()
            .ok_or(JwtError::MissingVerificationKey)?;
        let algorithm = self.inner.algorithm.backend();
        (*self
            .inner
            .verification_key_format
            .get_or_init(|| verification_key.validate_for_decode(algorithm)))?;

        ensure_crypto_provider()?;
        let signing_input = &token[..header_segment.len() + 1 + payload_segment.len()];
        let verified = jwt_crypto::verify(
            signature_segment,
            signing_input.as_bytes(),
            verification_key.backend(),
            algorithm,
        )
        .map_err(|error| error_map::map_decode_error(&error, verification_key.family()))?;
        if !verified {
            return Err(JwtError::InvalidToken { segment: "token" });
        }

        // 阶段 4：仅在验签通过后解码已认证 payload，并单遍执行预算校验、标准声明检查与业务解码。
        let decoded_payload = claims::decode_payload(payload_segment)?;
        let now = if validation.needs_clock() {
            Some(resolve_now()?)
        } else {
            None
        };
        claims::decode_and_validate_claims(&decoded_payload, validation, now)
    }
}
