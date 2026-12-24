use std::time::Instant;

use crate::jwt::JwtError;

/// 记录 JWT 编解码器全局初始化结果与脱敏耗时事件。
pub(crate) fn record_client_init(result: &Result<(), JwtError>, started: Instant) {
    super::record_client_init_event!("axutils::jwt", "codec_init", result, started, error_kind);
}

fn error_kind(error: &JwtError) -> &'static str {
    match error {
        JwtError::InvalidConfig { .. } => "invalid_config",
        JwtError::InvalidKey { .. } => "invalid_key",
        JwtError::UnsupportedKeyFormat { .. } => "unsupported_key_format",
        JwtError::MissingSigningKey => "missing_signing_key",
        JwtError::MissingVerificationKey => "missing_verification_key",
        JwtError::NotInitialized => "not_initialized",
        JwtError::AlreadyInitialized => "already_initialized",
        JwtError::TokenTooLarge { .. } => "token_too_large",
        JwtError::ClaimsTooLarge { .. } => "claims_too_large",
        JwtError::InvalidHeader { .. } => "invalid_header",
        JwtError::InvalidClaim { .. } => "invalid_claim",
        JwtError::MissingRequiredClaim { .. } => "missing_required_claim",
        JwtError::InvalidToken { .. } => "invalid_token",
    }
}
