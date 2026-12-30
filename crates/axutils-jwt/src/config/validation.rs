//! JWT 标准声明验证规则（[`JwtValidation`]）及允许列表/字符串预算校验。

use std::{fmt, iter};

use crate::error::JwtError;

/// 时间校验允许的最大时钟宽限秒数（24 小时）。
const MAX_LEEWAY: u64 = 86_400;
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
        self.with_audiences(iter::once(value))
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
        self.with_issuers(iter::once(value))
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
