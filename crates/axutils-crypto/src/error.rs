//! 密码学与安全随机子包统一脱敏错误类型。
//!
//! [`CryptoError`] 仅记录字节长度、位置偏移、静态操作名称与已脱敏的 [`CodecError`]，
//! 全链路（`Display`、`Debug`、`Error::source`）绝不暴露密钥、明文、密文、IV 或底层
//! 密码库未脱敏错误细节。全局单例初始化状态错误由 [`axutils_core::cell::GlobalError`]
//! 独立承载，不再混入本枚举。

use std::{error::Error, fmt};

use axutils_codec::CodecError;
use axutils_core::error::{ErrorCategory, ErrorMeta};

/// `axutils-crypto` 全部密码学与安全随机能力共享的业务错误类型。
///
/// 枚举标注 `#[non_exhaustive]`，后续次版本可扩展新变体而不破坏匹配。
#[non_exhaustive]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CryptoError {
    /// 输出长度计算溢出，或无法为指定操作预留精确结果缓冲区。
    OutputTooLarge {
        /// 触发容量溢出或分配失败的静态操作名称。
        operation: &'static str,
    },
    /// 复用 `axutils-codec` 执行十六进制、Base64 或文本编码转换时发生的脱敏编解码错误。
    Codec(CodecError),
    /// AES 密钥长度不是 16、24 或 32 字节。
    #[cfg(feature = "aes")]
    #[cfg_attr(docsrs, doc(cfg(feature = "aes")))]
    InvalidKeyLength {
        /// 实际提供的密钥字节长度。
        length: usize,
    },
    /// 显式 IV/nonce 长度与所选 AES 模式要求不匹配。
    #[cfg(feature = "aes")]
    #[cfg_attr(docsrs, doc(cfg(feature = "aes")))]
    InvalidIvLength {
        /// 所选模式要求的 IV/nonce 字节长度（GCM 为 12，CBC-PKCS7 为 16）。
        expected: usize,
        /// 实际提供的 IV/nonce 字节长度。
        length: usize,
    },
    /// 密文容器或密文主体短于当前模式允许的绝对最小字节长度。
    #[cfg(feature = "aes")]
    #[cfg_attr(docsrs, doc(cfg(feature = "aes")))]
    CiphertextTooShort {
        /// 当前调用形态下的绝对最小字节长度。
        minimum: usize,
        /// 实际输入的字节长度。
        length: usize,
    },
    /// 解密失败：认证标签校验失败、填充非法、块长非法或密文被篡改。
    ///
    /// 有意不区分具体失败原因，防止向调用方或外部攻击者暴露 padding oracle 侧信道信号。
    #[cfg(feature = "aes")]
    #[cfg_attr(docsrs, doc(cfg(feature = "aes")))]
    Decrypt,
    /// 加密失败；不透传底层加密后端的具体错误细节。
    #[cfg(feature = "aes")]
    #[cfg_attr(docsrs, doc(cfg(feature = "aes")))]
    Encrypt,
    /// 当前 AES 模式不支持附加认证数据（仅 AEAD 模式如 GCM 支持 AAD）。
    #[cfg(feature = "aes")]
    #[cfg_attr(docsrs, doc(cfg(feature = "aes")))]
    UnsupportedAad,
    /// 操作系统密码学安全随机源不可用。
    #[cfg(any(feature = "aes", feature = "secure-random"))]
    #[cfg_attr(docsrs, doc(cfg(any(feature = "aes", feature = "secure-random"))))]
    RandomSource,
    /// HMAC 密钥为空，拒绝降级为无密钥摘要。
    #[cfg(feature = "hmac")]
    #[cfg_attr(docsrs, doc(cfg(feature = "hmac")))]
    EmptyHmacKey,
}

impl From<CodecError> for CryptoError {
    /// 将 `axutils-codec` 错误转换为 [`CryptoError`]，其中容量溢出统一归一化为
    /// [`CryptoError::OutputTooLarge`]。
    fn from(error: CodecError) -> Self {
        match error {
            CodecError::OutputTooLarge { operation } => Self::OutputTooLarge { operation },
            other => Self::Codec(other),
        }
    }
}

impl fmt::Display for CryptoError {
    /// 仅格式化稳定脱敏说明与非敏感元数据，绝不回显明文、密文、密钥或 IV。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutputTooLarge { operation } => {
                write!(
                    f,
                    "output too large to allocate for operation `{operation}`"
                )
            }
            Self::Codec(error) => fmt::Display::fmt(error, f),
            #[cfg(feature = "aes")]
            Self::InvalidKeyLength { length } => {
                write!(
                    f,
                    "invalid AES key length {length}; expected 16, 24 or 32 bytes"
                )
            }
            #[cfg(feature = "aes")]
            Self::InvalidIvLength { expected, length } => {
                write!(
                    f,
                    "invalid IV/nonce length {length}; expected {expected} bytes"
                )
            }
            #[cfg(feature = "aes")]
            Self::CiphertextTooShort { minimum, length } => {
                write!(f, "ciphertext too short: {length} bytes, minimum {minimum}")
            }
            #[cfg(feature = "aes")]
            Self::Decrypt => f.write_str("decryption failed"),
            #[cfg(feature = "aes")]
            Self::Encrypt => f.write_str("encryption failed"),
            #[cfg(feature = "aes")]
            Self::UnsupportedAad => {
                f.write_str("associated data (AAD) is only supported in authenticated AES modes")
            }
            #[cfg(any(feature = "aes", feature = "secure-random"))]
            Self::RandomSource => f.write_str("operating system random source unavailable"),
            #[cfg(feature = "hmac")]
            Self::EmptyHmacKey => f.write_str("HMAC key must not be empty"),
        }
    }
}

impl Error for CryptoError {
    /// 全链路脱敏边界：恒返回 `None`，绝不向外暴露任何底层第三方错误对象。
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        None
    }
}

impl ErrorMeta for CryptoError {
    /// 返回与重试和告警策略对齐的高层错误分类。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::OutputTooLarge { .. } => ErrorCategory::InvalidInput,
            Self::Codec(error) => error.category(),
            #[cfg(feature = "aes")]
            Self::InvalidKeyLength { .. }
            | Self::InvalidIvLength { .. }
            | Self::CiphertextTooShort { .. }
            | Self::UnsupportedAad => ErrorCategory::InvalidInput,
            #[cfg(feature = "aes")]
            Self::Decrypt => ErrorCategory::Auth,
            #[cfg(feature = "aes")]
            Self::Encrypt => ErrorCategory::Internal,
            #[cfg(any(feature = "aes", feature = "secure-random"))]
            Self::RandomSource => ErrorCategory::Internal,
            #[cfg(feature = "hmac")]
            Self::EmptyHmacKey => ErrorCategory::InvalidInput,
        }
    }

    /// 返回用于观测日志与指标的稳定小写蛇形错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::OutputTooLarge { .. } => "crypto_output_too_large",
            Self::Codec(error) => error.error_code(),
            #[cfg(feature = "aes")]
            Self::InvalidKeyLength { .. } => "crypto_invalid_key_length",
            #[cfg(feature = "aes")]
            Self::InvalidIvLength { .. } => "crypto_invalid_iv_length",
            #[cfg(feature = "aes")]
            Self::CiphertextTooShort { .. } => "crypto_ciphertext_too_short",
            #[cfg(feature = "aes")]
            Self::Decrypt => "crypto_decrypt_failed",
            #[cfg(feature = "aes")]
            Self::Encrypt => "crypto_encrypt_failed",
            #[cfg(feature = "aes")]
            Self::UnsupportedAad => "crypto_unsupported_aad",
            #[cfg(any(feature = "aes", feature = "secure-random"))]
            Self::RandomSource => "crypto_random_source_unavailable",
            #[cfg(feature = "hmac")]
            Self::EmptyHmacKey => "crypto_empty_hmac_key",
        }
    }

    /// 密码学校验与底层故障均不具备自动重试语义。
    fn is_retryable(&self) -> bool {
        false
    }
}
