//! 可克隆、固定算法的 JWS 编解码器 [`JwtCodec`] 及其构造方法。

use std::{
    fmt,
    sync::{Arc, OnceLock},
};

use jsonwebtoken::crypto::CryptoProvider;

use crate::{
    algorithm::JwtAlgorithm,
    clock::{Clock, SystemClock},
    config::{JwtConfig, JwtValidation},
    error::JwtError,
    key::{JwtSigningKey, JwtVerificationKey},
};

mod decode;
mod encode;
mod error_map;

/// 紧凑 JWS 令牌允许的最大 UTF-8 字节长度（64 KiB）。
pub(crate) const MAX_TOKEN_BYTES: usize = 64 * 1024;

/// 在调用后端签发或验签前确认 `jsonwebtoken` 进程级加密提供者已就绪。
pub(super) fn ensure_crypto_provider() -> Result<(), JwtError> {
    CryptoProvider::try_get_default()
        .map(|_| ())
        .ok_or(JwtError::InvalidConfig {
            field: "crypto_provider",
        })
}

/// [`JwtCodec`] 内部共享的不可变算法、密钥、公钥检查缓存与验证规则状态。
pub(super) struct JwtCodecInner {
    /// 签发与验签共用的固定 JWS 算法。
    pub(super) algorithm: JwtAlgorithm,
    /// 可选签名密钥。
    pub(super) signing_key: Option<JwtSigningKey>,
    /// 可选验证密钥。
    pub(super) verification_key: Option<JwtVerificationKey>,
    /// 本实例固定算法和公钥的首次格式检查缓存（含失败结果），避免重复解析公钥点。
    pub(super) verification_key_format: OnceLock<Result<(), JwtError>>,
    /// 验签通过后应用的标准声明验证规则。
    pub(super) validation: JwtValidation,
}

/// 已完成配置校验、可低成本 [`Clone`] 共享的固定算法 JWS 编解码器。
///
/// 内部使用 [`Arc`] 持有密钥与验证规则，因此支持跨线程廉价克隆共享而不复制密钥字节。
/// 推荐通过 [`Self::signer`]、[`Self::verifier`]、[`Self::duplex`] 或 [`Self::new`] 构造；
/// 默认使用 [`SystemClock`] 读取当前 Unix 时间戳，也可通过 [`Self::with_clock`] 绑定自定义
/// [`Clock`] 实现。
///
/// # Examples
///
/// ```
/// use axutils_jwt::{
///     JwtAlgorithm, JwtCodec, JwtError, JwtSigningKey, JwtValidation, JwtVerificationKey,
/// };
///
/// let codec = JwtCodec::duplex(
///     JwtAlgorithm::Hs256,
///     JwtSigningKey::from_hmac_secret([0x11; 32])?,
///     JwtVerificationKey::from_hmac_secret([0x11; 32])?,
///     JwtValidation::new(),
/// )?;
/// let cloned = codec.clone();
/// let token = cloned.encode(&serde_json::json!({ "exp": 2_000_000_000u64, "sub": "u1" }))?;
/// let claims: serde_json::Value = codec.decode_at(&token, 1_900_000_000)?;
/// assert_eq!(claims["sub"], "u1");
/// # Ok::<(), JwtError>(())
/// ```
#[derive(Clone)]
pub struct JwtCodec {
    /// 通过 `Arc` 共享的密钥、算法与验证规则核心状态。
    pub(super) inner: Arc<JwtCodecInner>,
    /// 用于 `decode` 时读取当前 Unix 秒级时间戳的可注入时钟。
    pub(super) clock: Arc<dyn Clock>,
}

impl fmt::Debug for JwtCodec {
    /// 仅打印算法、密钥配置状态与脱敏后的验证规则，绝不泄露密钥或自定义时钟内部数据。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JwtCodec")
            .field("algorithm", &self.inner.algorithm)
            .field("has_signing_key", &self.inner.signing_key.is_some())
            .field(
                "has_verification_key",
                &self.inner.verification_key.is_some(),
            )
            .field("validation", &self.inner.validation)
            .finish()
    }
}

impl fmt::Display for JwtCodec {
    /// 输出脱敏的编解码器配置摘要。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "JwtCodec(algorithm={:?}, signing_key={}, verification_key={})",
            self.inner.algorithm,
            if self.inner.signing_key.is_some() {
                "configured"
            } else {
                "absent"
            },
            if self.inner.verification_key.is_some() {
                "configured"
            } else {
                "absent"
            }
        )
    }
}

impl JwtCodec {
    /// 消费已校验的 [`JwtConfig`] 创建编解码器实例，默认绑定 [`SystemClock`]。
    #[must_use]
    pub fn new(config: JwtConfig) -> Self {
        let JwtConfig {
            algorithm,
            signing_key,
            verification_key,
            validation,
        } = config;
        Self {
            inner: Arc::new(JwtCodecInner {
                algorithm,
                signing_key,
                verification_key,
                verification_key_format: OnceLock::new(),
                validation,
            }),
            clock: Arc::new(SystemClock),
        }
    }

    /// 创建仅具备签发能力的编解码器实例（不持有验证密钥）。
    ///
    /// 调用该实例的 [`Self::decode`] 系列方法将在 Header 校验通过后返回
    /// [`JwtError::MissingVerificationKey`]。
    ///
    /// # Errors
    ///
    /// 签名密钥与 `algorithm` 不匹配、长度不足或格式角色不符时返回 [`JwtError::InvalidKey`]。
    pub fn signer(algorithm: JwtAlgorithm, signing_key: JwtSigningKey) -> Result<Self, JwtError> {
        let config = JwtConfig::new(algorithm, Some(signing_key), None, JwtValidation::new())?;
        Ok(Self::new(config))
    }

    /// 创建仅具备验签解码能力的编解码器实例（不持有签名密钥）。
    ///
    /// 调用该实例的 [`Self::encode`] 将返回 [`JwtError::MissingSigningKey`]。
    ///
    /// # Errors
    ///
    /// 验证密钥与 `algorithm` 不匹配或强度不足时返回 [`JwtError::InvalidKey`]。
    pub fn verifier(
        algorithm: JwtAlgorithm,
        verification_key: JwtVerificationKey,
        validation: JwtValidation,
    ) -> Result<Self, JwtError> {
        let config = JwtConfig::new(algorithm, None, Some(verification_key), validation)?;
        Ok(Self::new(config))
    }

    /// 创建同时具备签发与验签能力的双工编解码器实例。
    ///
    /// # Errors
    ///
    /// 任一侧密钥与 `algorithm` 不匹配、长度不足或角色不符时返回 [`JwtError::InvalidKey`]。
    pub fn duplex(
        algorithm: JwtAlgorithm,
        signing_key: JwtSigningKey,
        verification_key: JwtVerificationKey,
        validation: JwtValidation,
    ) -> Result<Self, JwtError> {
        let config = JwtConfig::new(
            algorithm,
            Some(signing_key),
            Some(verification_key),
            validation,
        )?;
        Ok(Self::new(config))
    }

    /// 为当前编解码器绑定自定义 [`Clock`] 实现，供 [`Self::decode`] 在校验时间声明时使用。
    ///
    /// 该操作共享底层密钥与验证规则的 [`Arc`]，不会复制任何密钥材料。
    #[must_use]
    pub fn with_clock<C: Clock + 'static>(mut self, clock: C) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// 返回当前编解码器绑定的固定 JWS 算法。
    #[must_use]
    pub fn algorithm(&self) -> JwtAlgorithm {
        self.inner.algorithm
    }

    /// 返回当前编解码器是否已配置签名密钥（可执行 [`Self::encode`]）。
    #[must_use]
    pub fn can_sign(&self) -> bool {
        self.inner.signing_key.is_some()
    }

    /// 返回当前编解码器是否已配置验签密钥（可执行 [`Self::decode`] / [`Self::verify`]）。
    #[must_use]
    pub fn can_verify(&self) -> bool {
        self.inner.verification_key.is_some()
    }
}
