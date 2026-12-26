//! `jsonwebtoken` 底层签发/验签错误的脱敏分类映射。
//!
//! 丢弃上游错误携带的原始消息与密钥诊断详情，仅保留稳定的脱敏 [`JwtError`] 变体。

use jsonwebtoken::errors::{Error as JsonWebTokenError, ErrorKind};

use crate::{algorithm::KeyFamily, error::JwtError};

/// 将后端签发错误映射为脱敏 [`JwtError`]。
pub(super) fn map_encode_error(error: &JsonWebTokenError) -> JwtError {
    match error.kind() {
        ErrorKind::InvalidEcdsaKey
        | ErrorKind::InvalidEddsaKey
        | ErrorKind::InvalidKeyFormat
        | ErrorKind::InvalidRsaKey(_)
        | ErrorKind::RsaFailedSigning
        | ErrorKind::Signing(_)
        | ErrorKind::Provider(_) => JwtError::UnsupportedKeyFormat {
            kind: "signing_key",
        },
        ErrorKind::InvalidAlgorithm => JwtError::InvalidKey {
            kind: "signing_algorithm",
        },
        _ => JwtError::InvalidToken { segment: "encode" },
    }
}

/// 将后端验签错误映射为脱敏 [`JwtError`]。
pub(super) fn map_decode_error(error: &JsonWebTokenError, family: KeyFamily) -> JwtError {
    match error.kind() {
        ErrorKind::InvalidEcdsaKey
        | ErrorKind::InvalidEddsaKey
        | ErrorKind::InvalidKeyFormat
        | ErrorKind::InvalidRsaKey(_)
        | ErrorKind::Provider(_)
            if family != KeyFamily::Hmac =>
        {
            JwtError::UnsupportedKeyFormat {
                kind: "verification_key",
            }
        }
        ErrorKind::InvalidAlgorithm => JwtError::InvalidHeader { field: "alg" },
        _ => JwtError::InvalidToken { segment: "token" },
    }
}

#[cfg(test)]
mod tests {
    use jsonwebtoken::errors::{Error, ErrorKind};

    use super::{map_decode_error, map_encode_error};
    use crate::{algorithm::KeyFamily, error::JwtError};

    #[test]
    fn encode_error_mapping_covers_key_algorithm_and_generic_categories() {
        assert_eq!(
            map_encode_error(&Error::from(ErrorKind::InvalidKeyFormat)),
            JwtError::UnsupportedKeyFormat {
                kind: "signing_key"
            }
        );
        assert_eq!(
            map_encode_error(&Error::from(ErrorKind::InvalidAlgorithm)),
            JwtError::InvalidKey {
                kind: "signing_algorithm"
            }
        );
        assert_eq!(
            map_encode_error(&Error::from(ErrorKind::InvalidToken)),
            JwtError::InvalidToken { segment: "encode" }
        );
    }

    #[test]
    fn decode_error_mapping_distinguishes_hmac_asymmetric_and_algorithm_errors() {
        assert_eq!(
            map_decode_error(&Error::from(ErrorKind::InvalidKeyFormat), KeyFamily::Rsa),
            JwtError::UnsupportedKeyFormat {
                kind: "verification_key"
            }
        );
        assert_eq!(
            map_decode_error(&Error::from(ErrorKind::InvalidKeyFormat), KeyFamily::Hmac),
            JwtError::InvalidToken { segment: "token" }
        );
        assert_eq!(
            map_decode_error(&Error::from(ErrorKind::InvalidAlgorithm), KeyFamily::Hmac),
            JwtError::InvalidHeader { field: "alg" }
        );
        assert_eq!(
            map_decode_error(&Error::from(ErrorKind::InvalidSignature), KeyFamily::Ed),
            JwtError::InvalidToken { segment: "token" }
        );
    }
}
