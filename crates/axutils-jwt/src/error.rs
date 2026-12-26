//! JWT 领域脱敏错误定义与 [`ErrorMeta`] 元数据实现。
//!
//! [`JwtError`] 仅保存固定字段名、固定阶段名、字节长度与限制上限等非敏感元数据，
//! `Display`、`Debug` 与 [`Error::source`] 均严禁泄露令牌、密钥、声明内容或底层库原始错误文本。

use std::{error::Error, fmt};

use axutils_core::error::{ErrorCategory, ErrorMeta};

/// JWT 签发与验签能力返回的脱敏、稳定错误枚举。
///
/// 枚举标注 `#[non_exhaustive]`，后续次版本可扩展新变体而不破坏调用方匹配。
/// 全局单例生命周期错误已独立收口至 `axutils_core::cell::GlobalError`，不再混入本枚举。
///
/// # Examples
///
/// ```
/// use axutils_core::error::{ErrorCategory, ErrorMeta};
/// use axutils_jwt::JwtError;
///
/// let error = JwtError::InvalidClaim { claim: "exp" };
/// assert_eq!(error.category(), ErrorCategory::Auth);
/// assert_eq!(error.error_code(), "jwt_invalid_claim");
/// assert!(!error.is_retryable());
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JwtError {
    /// 配置字段、允许列表或资源限制无效。
    InvalidConfig {
        /// 无效配置的固定字段分类（如 `"keys"`、`"leeway"`、`"crypto_provider"`），
        /// 不包含密钥、口令或其他配置值。
        field: &'static str,
    },
    /// 密钥角色、算法族、长度或参数（如 RSA 模数位宽、EC 曲线）不匹配。
    InvalidKey {
        /// 密钥错误的固定分类，不包含密钥材料或 PEM 原文。
        kind: &'static str,
    },
    /// 密钥格式无法被当前后端解析或不在承诺支持范围内。
    UnsupportedKeyFormat {
        /// 不支持的密钥格式固定分类，不包含密钥材料或底层错误文本。
        kind: &'static str,
    },
    /// 当前编解码器未配置签名密钥，无法执行签发操作。
    MissingSigningKey,
    /// 当前编解码器未配置验证密钥，无法执行验签操作。
    MissingVerificationKey,
    /// 紧凑 JWT 令牌超过固定 UTF-8 字节上限（64 KiB）。
    TokenTooLarge {
        /// 实际令牌的 UTF-8 字节长度（非字符数），不包含令牌内容。
        length: usize,
        /// 允许的最大 UTF-8 字节长度上限。
        limit: usize,
    },
    /// 待签发 claims 序列化后的 JSON 超过固定 UTF-8 字节上限（32 KiB）。
    ClaimsTooLarge {
        /// 已捕获的 claims JSON 字节长度，不包含声明原文。
        length: usize,
        /// 允许的最大 claims JSON 字节上限。
        limit: usize,
    },
    /// JWS Header 字节超限、段数错误、Base64URL/JSON 无效或字段/算法不符合白名单。
    InvalidHeader {
        /// Header 错误的固定子分类（如 `"segments"`、`"missing"`、`"size"`、`"base64"`、
        /// `"json"`、`"trailing"`、`"typ"`、`"alg"`），不包含 Header 原文。
        field: &'static str,
    },
    /// 已验签载荷中的标准声明类型错误、时间越界、时钟异常或允许列表不匹配。
    InvalidClaim {
        /// 无效标准声明的固定名称（如 `"exp"`、`"nbf"`、`"iat"`、`"aud"`、`"iss"`、`"sub"`、`"clock"`），
        /// 不包含声明值。
        claim: &'static str,
    },
    /// 验证规则要求存在但已验签载荷中缺失的标准声明。
    MissingRequiredClaim {
        /// 缺失的标准声明固定名称，不包含令牌或其他声明内容。
        claim: &'static str,
    },
    /// 令牌签名验证失败、载荷结构/资源预算超限或目标业务类型反序列化失败。
    InvalidToken {
        /// 失败处理阶段的固定分类（如 `"token"`、`"payload_base64"`、`"claims_size"`、`"claims"`、`"encode"`），
        /// 不包含令牌、签名、载荷原文或底层错误详情。
        segment: &'static str,
    },
}

impl fmt::Display for JwtError {
    /// 仅输出固定英文描述与脱敏元数据，绝不回显令牌、密钥或声明值。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { field } => {
                write!(formatter, "invalid JWT configuration: {field}")
            }
            Self::InvalidKey { kind } => write!(formatter, "invalid JWT key: {kind}"),
            Self::UnsupportedKeyFormat { kind } => {
                write!(formatter, "unsupported JWT key format: {kind}")
            }
            Self::MissingSigningKey => formatter.write_str("JWT signing key is not configured"),
            Self::MissingVerificationKey => {
                formatter.write_str("JWT verification key is not configured")
            }
            Self::TokenTooLarge { length, limit } => {
                write!(
                    formatter,
                    "JWT token exceeds the {limit}-byte limit (length {length})"
                )
            }
            Self::ClaimsTooLarge { length, limit } => write!(
                formatter,
                "JWT claims exceed the {limit}-byte limit (length {length})"
            ),
            Self::InvalidHeader { field } => write!(formatter, "invalid JWT header: {field}"),
            Self::InvalidClaim { claim } => write!(formatter, "invalid JWT claim: {claim}"),
            Self::MissingRequiredClaim { claim } => {
                write!(formatter, "missing required JWT claim: {claim}")
            }
            Self::InvalidToken { segment } => write!(formatter, "invalid JWT token: {segment}"),
        }
    }
}

impl Error for JwtError {}

impl ErrorMeta for JwtError {
    /// 按配置/输入越界/认证失败三大稳定分类归类，供上层观测与错误处理统一映射。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::InvalidConfig { .. }
            | Self::InvalidKey { .. }
            | Self::UnsupportedKeyFormat { .. }
            | Self::MissingSigningKey
            | Self::MissingVerificationKey => ErrorCategory::Config,
            Self::TokenTooLarge { .. } | Self::ClaimsTooLarge { .. } => ErrorCategory::InvalidInput,
            Self::InvalidHeader { .. }
            | Self::InvalidClaim { .. }
            | Self::MissingRequiredClaim { .. }
            | Self::InvalidToken { .. } => ErrorCategory::Auth,
        }
    }

    /// 返回用于日志、指标与告警的稳定小写蛇形脱敏错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidConfig { .. } => "jwt_invalid_config",
            Self::InvalidKey { .. } => "jwt_invalid_key",
            Self::UnsupportedKeyFormat { .. } => "jwt_unsupported_key_format",
            Self::MissingSigningKey => "jwt_missing_signing_key",
            Self::MissingVerificationKey => "jwt_missing_verification_key",
            Self::TokenTooLarge { .. } => "jwt_token_too_large",
            Self::ClaimsTooLarge { .. } => "jwt_claims_too_large",
            Self::InvalidHeader { .. } => "jwt_invalid_header",
            Self::InvalidClaim { .. } => "jwt_invalid_claim",
            Self::MissingRequiredClaim { .. } => "jwt_missing_required_claim",
            Self::InvalidToken { .. } => "jwt_invalid_token",
        }
    }

    /// JWT 签发与验签失败均为确定性错误，默认不可自动重试。
    fn is_retryable(&self) -> bool {
        false
    }
}
