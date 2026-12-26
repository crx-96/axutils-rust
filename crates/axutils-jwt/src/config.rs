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

/// 时间校验允许的最大时钟宽限秒数（24 小时）。
pub(crate) const MAX_LEEWAY: u64 = 86_400;
/// 标准字符串声明（`aud`/`iss`/`sub`）单项最大 UTF-8 字节数（4 KiB）。
pub(crate) const MAX_CLAIM_STRING_BYTES: usize = 4 * 1024;
/// 允许列表（`audience`/`issuers`）及令牌 `aud` 数组的最大条目数。
pub(crate) const MAX_ALLOWLIST_ITEMS: usize = 32;

/// JWT 标准声明验证规则。
///
/// [`Self::new`] 默认要求并校验 `exp`，默认时钟宽限期 `leeway` 为 60 秒；默认不强制
/// 也不校验 `nbf`、`iat`，也不强制 `aud`、`iss` 或 `sub`。`with_require_*` 仅控制声明
/// 存在性，`with_validate_*` 仅控制时间语义比较（字段存在时始终检查其合法类型）。
///
/// `Debug` 与 `Display` 仅输出脱敏后的开关与集合计数，不暴露 `audience`/`issuers`/`subject` 原文。
///
/// # Examples
///
/// ```
/// use axutils_jwt::{JwtError, JwtValidation};
///
/// let validation = JwtValidation::new()
///     .with_validate_nbf(true)
///     .with_validate_iat(true)
///     .with_issuer("auth.example.com")?
///     .with_leeway(30)?;
/// let _ = format!("{validation:?}");
/// # Ok::<(), JwtError>(())
/// ```
#[derive(Clone)]
pub struct JwtValidation {
    /// 是否将 `exp` 与当前时间比较（`exp + leeway >= now`）。
    pub(crate) validate_exp: bool,
    /// 是否强制要求 `exp` 声明存在。
    pub(crate) require_exp: bool,
    /// 是否将 `nbf` 与当前时间比较（`nbf <= now + leeway`）。
    pub(crate) validate_nbf: bool,
    /// 是否强制要求 `nbf` 声明存在。
    pub(crate) require_nbf: bool,
    /// 是否将 `iat` 与当前时间比较（`iat <= now + leeway`，拒绝来自未来的签发时间）。
    pub(crate) validate_iat: bool,
    /// 是否强制要求 `iat` 声明存在。
    pub(crate) require_iat: bool,
    /// 是否强制要求 `aud` 声明存在。
    pub(crate) require_aud: bool,
    /// 是否强制要求 `iss` 声明存在。
    pub(crate) require_iss: bool,
    /// 是否强制要求 `sub` 声明存在。
    pub(crate) require_sub: bool,
    /// 可选的允许受众列表；配置后令牌 `aud` 必须至少命中其中一项。
    pub(crate) audience: Option<Vec<String>>,
    /// 可选的允许签发方列表；配置后令牌 `iss` 必须精确命中其中一项。
    pub(crate) issuers: Option<Vec<String>>,
    /// 可选的期望主体值；配置后令牌 `sub` 必须与其精确相等。
    pub(crate) subject: Option<String>,
    /// 时间比较允许的时钟偏差宽限秒数（范围 `0..=86_400`）。
    pub(crate) leeway: u64,
}

impl fmt::Debug for JwtValidation {
    /// 仅打印规则开关、允许列表条目数量与宽限秒数，不泄露允许列表或主体明文。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JwtValidation")
            .field("validate_exp", &self.validate_exp)
            .field("require_exp", &self.require_exp)
            .field("validate_nbf", &self.validate_nbf)
            .field("require_nbf", &self.require_nbf)
            .field("validate_iat", &self.validate_iat)
            .field("require_iat", &self.require_iat)
            .field("require_aud", &self.require_aud)
            .field("require_iss", &self.require_iss)
            .field("require_sub", &self.require_sub)
            .field(
                "audience_count",
                &self.audience.as_ref().map_or(0, Vec::len),
            )
            .field("issuer_count", &self.issuers.as_ref().map_or(0, Vec::len))
            .field("has_subject", &self.subject.is_some())
            .field("leeway", &self.leeway)
            .finish()
    }
}

impl fmt::Display for JwtValidation {
    /// 输出固定脱敏占位文本。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("JwtValidation(<redacted allowlists>)")
    }
}

impl JwtValidation {
    /// 创建默认验证规则：要求并校验 `exp`，默认时钟宽限期为 60 秒。
    #[must_use]
    pub fn new() -> Self {
        Self {
            validate_exp: true,
            require_exp: true,
            validate_nbf: false,
            require_nbf: false,
            validate_iat: false,
            require_iat: false,
            require_aud: false,
            require_iss: false,
            require_sub: false,
            audience: None,
            issuers: None,
            subject: None,
            leeway: 60,
        }
    }

    /// 设置是否比较 `exp` 与当前 Unix 秒级时间戳。
    ///
    /// 当 `exp` 存在时始终校验其为非负整数；传入 `false` 仅关闭过期时间比较。
    #[must_use]
    pub const fn with_validate_exp(mut self, validate: bool) -> Self {
        self.validate_exp = validate;
        self
    }

    /// 设置是否要求 `exp` 声明必须存在。
    #[must_use]
    pub const fn with_require_exp(mut self, require: bool) -> Self {
        self.require_exp = require;
        self
    }

    /// 设置是否比较 `nbf` 与当前 Unix 秒级时间戳。
    ///
    /// 当 `nbf` 存在时始终校验其为非负整数；传入 `false` 仅关闭生效时间比较。
    #[must_use]
    pub const fn with_validate_nbf(mut self, validate: bool) -> Self {
        self.validate_nbf = validate;
        self
    }

    /// 设置是否要求 `nbf` 声明必须存在。
    #[must_use]
    pub const fn with_require_nbf(mut self, require: bool) -> Self {
        self.require_nbf = require;
        self
    }

    /// 设置是否比较 `iat` 与当前 Unix 秒级时间戳（拒绝 `iat > now + leeway` 的未来签发时间）。
    ///
    /// 当 `iat` 存在时始终校验其为非负整数；传入 `false` 仅关闭签发时间比较。
    #[must_use]
    pub const fn with_validate_iat(mut self, validate: bool) -> Self {
        self.validate_iat = validate;
        self
    }

    /// 设置是否要求 `iat` 声明必须存在。
    #[must_use]
    pub const fn with_require_iat(mut self, require: bool) -> Self {
        self.require_iat = require;
        self
    }

    /// 设置是否要求 `aud` 声明必须存在。
    ///
    /// 若未同时配置受众允许列表，则仅校验 `aud` 为非空字符串或非空字符串数组。
    #[must_use]
    pub const fn with_require_aud(mut self, require: bool) -> Self {
        self.require_aud = require;
        self
    }

    /// 设置是否要求 `iss` 声明必须存在。
    #[must_use]
    pub const fn with_require_iss(mut self, require: bool) -> Self {
        self.require_iss = require;
        self
    }

    /// 设置是否要求 `sub` 声明必须存在。
    #[must_use]
    pub const fn with_require_sub(mut self, require: bool) -> Self {
        self.require_sub = require;
        self
    }

    /// 设置允许的单个 `aud` 受众值。
    ///
    /// # Errors
    ///
    /// 值为空字符串、包含控制字符或超过 4 KiB 时返回 [`JwtError::InvalidConfig`]。
    pub fn with_audience(self, value: impl AsRef<str>) -> Result<Self, JwtError> {
        self.with_audiences(std::iter::once(value))
    }

    /// 设置 `aud` 受众允许列表。
    ///
    /// 集合必须非空且最多 32 项，每项不得为空、不得含控制字符、不得超过 4 KiB 且不得重复。
    ///
    /// # Errors
    ///
    /// 违反上述任意约束时返回 `JwtError::InvalidConfig { field: "audience" }`。
    pub fn with_audiences<I, S>(mut self, values: I) -> Result<Self, JwtError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.audience = Some(validate_allowlist(values, "audience")?);
        Ok(self)
    }

    /// 设置允许的单个 `iss` 签发方值。
    ///
    /// # Errors
    ///
    /// 值为空字符串、包含控制字符或超过 4 KiB 时返回 [`JwtError::InvalidConfig`]。
    pub fn with_issuer(self, value: impl AsRef<str>) -> Result<Self, JwtError> {
        self.with_issuers(std::iter::once(value))
    }

    /// 设置 `iss` 签发方允许列表。
    ///
    /// 集合约束与 [`Self::with_audiences`] 一致；令牌中的 `iss` 仅接受单个字符串而非数组。
    ///
    /// # Errors
    ///
    /// 集合为空、超 32 项、存在重复或元素非法时返回 `JwtError::InvalidConfig { field: "issuers" }`。
    pub fn with_issuers<I, S>(mut self, values: I) -> Result<Self, JwtError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.issuers = Some(validate_allowlist(values, "issuers")?);
        Ok(self)
    }

    /// 设置期望的单个 `sub` 主体值。
    ///
    /// # Errors
    ///
    /// 值为空字符串、包含控制字符或超过 4 KiB 时返回 `JwtError::InvalidConfig { field: "subject" }`。
    pub fn with_subject(mut self, value: impl AsRef<str>) -> Result<Self, JwtError> {
        self.subject = Some(validate_string(value.as_ref(), "subject")?);
        Ok(self)
    }

    /// 设置时间比较允许的时钟偏差宽限秒数（上限 `86_400` 秒）。
    ///
    /// `exp + leeway` 与 `now + leeway` 均使用受检加法，溢出时返回 [`JwtError::InvalidClaim`]。
    ///
    /// # Errors
    ///
    /// 超过 `86_400` 秒时返回 `JwtError::InvalidConfig { field: "leeway" }`。
    pub fn with_leeway(mut self, leeway: u64) -> Result<Self, JwtError> {
        if leeway > MAX_LEEWAY {
            return Err(JwtError::InvalidConfig { field: "leeway" });
        }
        self.leeway = leeway;
        Ok(self)
    }

    /// 判断当前验证规则是否需要向时钟读取当前 Unix 时间戳。
    pub(crate) const fn needs_clock(&self) -> bool {
        self.validate_exp || self.validate_nbf || self.validate_iat
    }
}

impl Default for JwtValidation {
    /// 等价于 [`Self::new`]。
    fn default() -> Self {
        Self::new()
    }
}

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

/// 校验非空、无重复且不超过数量与单值长度预算的字符串允许列表。
fn validate_allowlist<I, S>(values: I, field: &'static str) -> Result<Vec<String>, JwtError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut result = Vec::new();
    for value in values {
        if result.len() >= MAX_ALLOWLIST_ITEMS {
            return Err(JwtError::InvalidConfig { field });
        }
        let value = validate_string(value.as_ref(), field)?;
        if result.iter().any(|existing| existing == &value) {
            return Err(JwtError::InvalidConfig { field });
        }
        result.push(value);
    }
    if result.is_empty() {
        return Err(JwtError::InvalidConfig { field });
    }
    Ok(result)
}

/// 校验单个配置字符串非空、长度不超过 4 KiB 且不含任何 Unicode 控制字符。
fn validate_string(value: &str, field: &'static str) -> Result<String, JwtError> {
    if value.is_empty()
        || value.len() > MAX_CLAIM_STRING_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(JwtError::InvalidConfig { field });
    }
    Ok(value.to_owned())
}
