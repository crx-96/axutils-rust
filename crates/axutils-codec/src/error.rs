//! 编解码子包统一脱敏错误类型。
//!
//! [`CodecError`] 仅记录字节长度、偏移位置、静态编码标签与静态操作名称，严禁回显任何原始输入、
//! 解码输出或非法字符片段；[`Error::source`] 恒返回 `None`。

use std::{error::Error, fmt};

use axutils_core::error::{ErrorCategory, ErrorMeta};

/// `axutils-codec` 全部无密钥编解码与字符集转换能力共享的错误类型。
///
/// 枚举标注 `#[non_exhaustive]`，后续次版本可扩展新变体而不破坏调用方匹配。所有字段均已脱敏，
/// `Display` 与 `Debug` 均不会输出原始业务数据。
#[non_exhaustive]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CodecError {
    /// 十六进制输入字符串长度为奇数，无法按字节成对解码。
    OddHexLength {
        /// 输入字符串的字节长度。
        length: usize,
    },
    /// 定长十六进制输入字节长度与期望长度 `N * 2` 不符。
    InvalidHexLength {
        /// 期望的十六进制字符长度（`N * 2`）。
        expected: usize,
        /// 实际输入的字节长度。
        actual: usize,
    },
    /// 十六进制输入在指定字节位置包含非 `0-9a-fA-F` 字符。
    InvalidHex {
        /// 从 0 开始的首个非法字符字节偏移。
        position: usize,
    },
    /// 字节序列不是目标编码的合法文本（默认涵盖 UTF-8 校验失败）。
    TextDecodeInvalid {
        /// 目标编码的 WHATWG 名称标签，见 [`TextEncoding::as_str`](crate::TextEncoding::as_str)。
        encoding: &'static str,
        /// 从 0 开始的失败字节偏移；底层解码器未提供可靠偏移时为 `None`。
        position: Option<usize>,
    },
    /// 输出长度计算溢出，或无法为指定操作预留精确结果缓冲区。
    OutputTooLarge {
        /// 触发容量错误或溢出的静态操作名称。
        operation: &'static str,
    },
    /// 文本包含目标传统字符集无法表示的字符（UTF-8 编码不会产生此错误）。
    #[cfg(feature = "charset")]
    #[cfg_attr(docsrs, doc(cfg(feature = "charset")))]
    TextEncodeUnmappable {
        /// 目标编码的 WHATWG 名称标签。
        encoding: &'static str,
        /// 底层编码器报告的已读取 UTF-8 输入字节偏移（从 0 开始）。
        position: usize,
    },
    /// Base64 输入含非法字符、长度非法、非规范尾随比特或与填充模式不符。
    #[cfg(feature = "base64")]
    #[cfg_attr(docsrs, doc(cfg(feature = "base64")))]
    Base64Decode {
        /// 上游提供可靠偏移时的输入字节偏移；否则为 `None`。
        position: Option<usize>,
    },
}

impl fmt::Display for CodecError {
    /// 仅格式化稳定英文错误描述与非敏感元数据，绝不回显原始输入文本或字节。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OddHexLength { length } => write!(f, "hex string has odd length {length}"),
            Self::InvalidHexLength { expected, actual } => {
                write!(f, "hex string has length {actual}, expected {expected}")
            }
            Self::InvalidHex { position } => {
                write!(f, "invalid hex character at byte position {position}")
            }
            Self::TextDecodeInvalid { encoding, position } => match position {
                Some(pos) => write!(f, "invalid {encoding} byte sequence at position {pos}"),
                None => write!(f, "invalid {encoding} byte sequence"),
            },
            Self::OutputTooLarge { operation } => {
                write!(
                    f,
                    "output too large to allocate for operation `{operation}`"
                )
            }
            #[cfg(feature = "charset")]
            Self::TextEncodeUnmappable { encoding, position } => {
                write!(
                    f,
                    "text is not representable in {encoding} at position {position}"
                )
            }
            #[cfg(feature = "base64")]
            Self::Base64Decode { position } => match position {
                Some(pos) => write!(f, "invalid base64 input at position {pos}"),
                None => write!(f, "invalid base64 input"),
            },
        }
    }
}

impl Error for CodecError {}

impl ErrorMeta for CodecError {
    /// 将所有确定性编解码与容量溢出错误归类为 [`ErrorCategory::Codec`]。
    fn category(&self) -> ErrorCategory {
        ErrorCategory::Codec
    }

    /// 返回用于日志、指标与告警的稳定小写蛇形脱敏错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::OddHexLength { .. } => "codec_odd_hex_length",
            Self::InvalidHexLength { .. } => "codec_invalid_hex_length",
            Self::InvalidHex { .. } => "codec_invalid_hex",
            Self::TextDecodeInvalid { .. } => "codec_text_decode_invalid",
            Self::OutputTooLarge { .. } => "codec_output_too_large",
            #[cfg(feature = "charset")]
            Self::TextEncodeUnmappable { .. } => "codec_text_encode_unmappable",
            #[cfg(feature = "base64")]
            Self::Base64Decode { .. } => "codec_base64_decode",
        }
    }
}
