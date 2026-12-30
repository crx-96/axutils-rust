//! JWT 标准声明验证规则（[`JwtValidation`]）与编解码器配置（[`JwtConfig`]）。
//!
//! [`JwtValidation`] 负责约束 `exp`/`nbf`/`iat`/`aud`/`iss`/`sub` 及 `leeway` 规则；
//! [`JwtConfig`] 在构造期统一完成算法与密钥族匹配、HMAC 最小长度、RSA 2048 位模数下限
//! 与 EC 曲线匹配校验。

use std::fmt;

use crate::{
    algorithm::{EcCurve, JwtAlgorithm, KeyFamily},
    error::JwtError,
    key::{JwtSigningKey, JwtVerificationKey},
};

mod validation;

pub use validation::JwtValidation;
pub(crate) use validation::{MAX_ALLOWLIST_ITEMS, MAX_CLAIM_STRING_BYTES};

/// 构造 [`crate::JwtCodec`] 所需的算法、签名/验证密钥与声明验证规则集合。
///
/// 该配置在构造期完成全部算法与密钥一致性检查；本身不实现 `Clone`，移交给
/// [`crate::JwtCodec::new`] 后由编解码器通过内部 `Arc` 安全共享。
///
/// # Examples
///
/// ```
/// use axutils_jwt::{JwtAlgorithm, JwtConfig, JwtError, JwtSigningKey, JwtValidation};
///
/// let key = JwtSigningKey::from_hmac_secret([0x11; 32])?;
/// let config = JwtConfig::new(
///     JwtAlgorithm::Hs256,
///     Some(key),
///     None,
///     JwtValidation::new(),
/// )?;
/// let _ = format!("{config:?}");
/// # Ok::<(), JwtError>(())
/// ```
pub struct JwtConfig {
    /// 绑定的固定 JWS 签名算法。
    pub(crate) algorithm: JwtAlgorithm,
    /// 可选签名密钥（仅验证场景可为 `None`）。
    pub(crate) signing_key: Option<JwtSigningKey>,
    /// 可选验证密钥（仅签发场景可为 `None`）。
    pub(crate) verification_key: Option<JwtVerificationKey>,
    /// 验签通过后执行的标准声明验证规则。
    pub(crate) validation: JwtValidation,
}

impl fmt::Debug for JwtConfig {
    /// 仅打印算法、密钥配置状态与脱敏后的验证规则，绝不泄露密钥内容。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JwtConfig")
            .field("algorithm", &self.algorithm)
            .field("has_signing_key", &self.signing_key.is_some())
            .field("has_verification_key", &self.verification_key.is_some())
            .field("validation", &self.validation)
            .finish()
    }
}

impl fmt::Display for JwtConfig {
    /// 输出脱敏的配置摘要。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "JwtConfig(algorithm={:?}, signing_key={}, verification_key={})",
            self.algorithm,
            if self.signing_key.is_some() {
                "configured"
            } else {
                "absent"
            },
            if self.verification_key.is_some() {
                "configured"
            } else {
                "absent"
            }
        )
    }
}

impl JwtConfig {
    /// 构造 JWT 配置并校验算法、密钥族、安全强度与角色匹配关系。
    ///
    /// `signing_key` 与 `verification_key` 至少须提供其一，以支持仅签发、仅验证或双工服务。
    /// 构造期强制检查：
    /// - HMAC 最小密钥长度：HS256 >= 32 B、HS384 >= 48 B、HS512 >= 64 B；
    /// - RSA 模数位宽：>= 2048 bit，且禁止将公钥 DER 用作签名密钥；
    /// - ECDSA 曲线匹配：ES256 仅接受 P-256，ES384 仅接受 P-384。
    ///
    /// # Errors
    ///
    /// 双侧密钥同时缺失返回 [`JwtError::InvalidConfig`]；密钥与算法不匹配或强度不足返回
    /// [`JwtError::InvalidKey`]。
    pub fn new(
        algorithm: JwtAlgorithm,
        signing_key: Option<JwtSigningKey>,
        verification_key: Option<JwtVerificationKey>,
        validation: JwtValidation,
    ) -> Result<Self, JwtError> {
        if signing_key.is_none() && verification_key.is_none() {
            return Err(JwtError::InvalidConfig { field: "keys" });
        }

        // JwtValidation 的范围与允许列表约束已在 builder 阶段校验，此处集中检查算法与密钥匹配。
        let family = algorithm.family();
        if let Some(key) = signing_key.as_ref() {
            validate_key_for_algorithm(
                key.family(),
                key.rsa_modulus_bits(),
                key.ec_curve(),
                key.is_public_rsa_der(),
                family,
                algorithm,
                true,
            )?;
        }
        if let Some(key) = verification_key.as_ref() {
            validate_key_for_algorithm(
                key.family(),
                key.rsa_modulus_bits(),
                key.ec_curve(),
                false,
                family,
                algorithm,
                false,
            )?;
        }
        if let Some(minimum) = algorithm.hmac_minimum_secret_length() {
            if let Some(key) = signing_key.as_ref()
                && key.backend().as_bytes().len() < minimum
            {
                return Err(JwtError::InvalidKey {
                    kind: "hmac_secret_length",
                });
            }
            if let Some(key) = verification_key.as_ref()
                && key
                    .backend()
                    .try_get_as_bytes()
                    .map_or(true, |bytes| bytes.len() < minimum)
            {
                return Err(JwtError::InvalidKey {
                    kind: "hmac_secret_length",
                });
            }
        }

        Ok(Self {
            algorithm,
            signing_key,
            verification_key,
            validation,
        })
    }
}

/// 校验单个签名或验证密钥的算法族、RSA 模数位宽、RSA 公私钥角色与 EC 曲线是否与目标算法兼容。
fn validate_key_for_algorithm(
    key_family: KeyFamily,
    modulus_bits: Option<usize>,
    ec_curve: Option<EcCurve>,
    public_rsa_der: bool,
    expected_family: KeyFamily,
    algorithm: JwtAlgorithm,
    signing: bool,
) -> Result<(), JwtError> {
    if key_family != expected_family {
        return Err(JwtError::InvalidKey {
            kind: if signing {
                "signing_algorithm_key"
            } else {
                "verification_algorithm_key"
            },
        });
    }
    if signing && public_rsa_der {
        return Err(JwtError::InvalidKey {
            kind: "signing_key_role",
        });
    }
    if expected_family == KeyFamily::Rsa
        && let Some(bits) = modulus_bits
        && bits < 2048
    {
        return Err(JwtError::InvalidKey {
            kind: "rsa_modulus_bits",
        });
    }
    if expected_family == KeyFamily::Ec {
        let expected_curve = match algorithm {
            JwtAlgorithm::Es256 => Some(EcCurve::P256),
            JwtAlgorithm::Es384 => Some(EcCurve::P384),
            _ => None,
        };
        if let (Some(actual), Some(expected)) = (ec_curve, expected_curve)
            && actual != expected
        {
            return Err(JwtError::InvalidKey { kind: "ec_curve" });
        }
    }
    Ok(())
}
