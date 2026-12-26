//! 文本与字节序列之间的确定性编码/解码。
//!
//! [`TextEncoding::Utf8`] 基于标准库实现，默认可用且零第三方依赖；启用 `charset` feature 后，
//! 额外提供 6 种遵循 WHATWG Encoding Standard 的传统字符集变体（GBK、GB18030、Big5、
//! Shift_JIS、EUC-KR、windows-1252）。本模块不自动添加或剥离 BOM。

use std::{borrow::Cow, str};

#[cfg(feature = "charset")]
use encoding_rs::{DecoderResult, EncoderResult, Encoding};

use crate::error::CodecError;

/// 支持的文本字符编码。
///
/// 传统字符集变体遵循 WHATWG Encoding Standard：ISO-8859-1 / Latin-1 在该标准中映射为
/// `windows-1252`；`Gbk` 无法编码 GB18030 的 4 字节序列，需要完整覆盖时应使用 `Gb18030`。
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextEncoding {
    /// UTF-8，基于标准库实现，零第三方依赖。
    Utf8,
    /// GBK（简体中文）；无法输出 GB18030 专有的 4 字节序列。
    #[cfg(feature = "charset")]
    #[cfg_attr(docsrs, doc(cfg(feature = "charset")))]
    Gbk,
    /// GB18030（简体中文，完整覆盖 GBK 字符集）。
    #[cfg(feature = "charset")]
    #[cfg_attr(docsrs, doc(cfg(feature = "charset")))]
    Gb18030,
    /// Big5（繁体中文）。
    #[cfg(feature = "charset")]
    #[cfg_attr(docsrs, doc(cfg(feature = "charset")))]
    Big5,
    /// Shift_JIS（日文）。
    #[cfg(feature = "charset")]
    #[cfg_attr(docsrs, doc(cfg(feature = "charset")))]
    ShiftJis,
    /// EUC-KR（韩文）。
    #[cfg(feature = "charset")]
    #[cfg_attr(docsrs, doc(cfg(feature = "charset")))]
    EucKr,
    /// windows-1252（WHATWG 标准中 ISO-8859-1 / Latin-1 亦映射至此编码）。
    #[cfg(feature = "charset")]
    #[cfg_attr(docsrs, doc(cfg(feature = "charset")))]
    Windows1252,
}

impl TextEncoding {
    /// 返回与 WHATWG Encoding Standard 一致的编码名称标签。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_codec::TextEncoding;
    ///
    /// assert_eq!(TextEncoding::Utf8.as_str(), "UTF-8");
    /// ```
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            #[cfg(feature = "charset")]
            Self::Gbk => "GBK",
            #[cfg(feature = "charset")]
            Self::Gb18030 => "gb18030",
            #[cfg(feature = "charset")]
            Self::Big5 => "Big5",
            #[cfg(feature = "charset")]
            Self::ShiftJis => "Shift_JIS",
            #[cfg(feature = "charset")]
            Self::EucKr => "EUC-KR",
            #[cfg(feature = "charset")]
            Self::Windows1252 => "windows-1252",
        }
    }

    /// 按当前编码将 `text` 编码为独立拥有的字节向量。
    ///
    /// # Errors
    ///
    /// - 缓冲区容量计算溢出或预留失败时返回 [`CodecError::OutputTooLarge`]；
    /// - 启用 `charset` 后，传统编码遇到不可表示字符时返回 `CodecError::TextEncodeUnmappable`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_codec::TextEncoding;
    ///
    /// assert_eq!(TextEncoding::Utf8.encode("hello").unwrap(), b"hello");
    /// ```
    pub fn encode(&self, text: &str) -> Result<Vec<u8>, CodecError> {
        match self {
            Self::Utf8 => {
                let mut out = Vec::new();
                out.try_reserve_exact(text.len())
                    .map_err(|_| CodecError::OutputTooLarge {
                        operation: "text_encode_utf8",
                    })?;
                out.extend_from_slice(text.as_bytes());
                Ok(out)
            }
            #[cfg(feature = "charset")]
            other => {
                let (whatwg, label) = other.legacy_spec();
                encode_legacy(whatwg, label, text)
            }
        }
    }

    /// 按当前编码将字节序列解码为 `String`。
    ///
    /// # Errors
    ///
    /// - 字节序列不符合目标编码规范时返回 [`CodecError::TextDecodeInvalid`]；
    /// - 缓冲区容量计算溢出或预留失败时返回 [`CodecError::OutputTooLarge`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_codec::TextEncoding;
    ///
    /// assert_eq!(TextEncoding::Utf8.decode(b"hello").unwrap(), "hello");
    /// assert!(TextEncoding::Utf8.decode([0xFF, 0xFE]).is_err());
    /// ```
    pub fn decode(&self, bytes: impl AsRef<[u8]>) -> Result<String, CodecError> {
        let bytes = bytes.as_ref();
        match self {
            Self::Utf8 => match str::from_utf8(bytes) {
                Ok(valid) => {
                    let mut out = String::new();
                    out.try_reserve_exact(valid.len())
                        .map_err(|_| CodecError::OutputTooLarge {
                            operation: "text_decode_utf8",
                        })?;
                    out.push_str(valid);
                    Ok(out)
                }
                Err(error) => Err(CodecError::TextDecodeInvalid {
                    encoding: "UTF-8",
                    position: Some(error.valid_up_to()),
                }),
            },
            #[cfg(feature = "charset")]
            other => {
                let (whatwg, label) = other.legacy_spec();
                decode_legacy(whatwg, label, bytes)
            }
        }
    }

    /// 按当前编码将 `text` 转为字节切片或新分配向量；UTF-8 路径直接借用原切片，零拷贝。
    ///
    /// 供 `base64::encode_text` 与下游 `axutils-crypto` 摘要接口直接复用输入字节。
    ///
    /// # Errors
    ///
    /// 传统字符集编码失败时返回对应的 [`CodecError`]。
    pub fn encode_cow<'a>(&self, text: &'a str) -> Result<Cow<'a, [u8]>, CodecError> {
        match self {
            Self::Utf8 => Ok(Cow::Borrowed(text.as_bytes())),
            #[cfg(feature = "charset")]
            other => {
                let (whatwg, label) = other.legacy_spec();
                encode_legacy(whatwg, label, text).map(Cow::Owned)
            }
        }
    }

    /// 消费已拥有的字节缓冲区并按当前编码解码为 `String`；UTF-8 路径原地复用底层缓冲。
    ///
    /// 供 `base64::decode_text` 等已持有 `Vec<u8>` 的调用方消除额外拷贝。
    ///
    /// # Errors
    ///
    /// 字节序列非法或容量预留失败时返回对应的 [`CodecError`]。
    pub fn decode_vec(&self, bytes: Vec<u8>) -> Result<String, CodecError> {
        match self {
            Self::Utf8 => String::from_utf8(bytes).map_err(|error| CodecError::TextDecodeInvalid {
                encoding: "UTF-8",
                position: Some(error.utf8_error().valid_up_to()),
            }),
            #[cfg(feature = "charset")]
            other => {
                let (whatwg, label) = other.legacy_spec();
                decode_legacy(whatwg, label, &bytes)
            }
        }
    }

    /// 返回传统字符集变体对应的 `encoding_rs` 编码定义与 WHATWG 标签。
    #[cfg(feature = "charset")]
    fn legacy_spec(&self) -> (&'static Encoding, &'static str) {
        match self {
            Self::Gbk => (encoding_rs::GBK, "GBK"),
            Self::Gb18030 => (encoding_rs::GB18030, "gb18030"),
            Self::Big5 => (encoding_rs::BIG5, "Big5"),
            Self::ShiftJis => (encoding_rs::SHIFT_JIS, "Shift_JIS"),
            Self::EucKr => (encoding_rs::EUC_KR, "EUC-KR"),
            Self::Windows1252 => (encoding_rs::WINDOWS_1252, "windows-1252"),
            Self::Utf8 => unreachable!("UTF-8 is handled before legacy_spec"),
        }
    }
}

/// 使用无替换模式执行传统字符集编码，遇到不可映射字符立即报错并保留已读取 UTF-8 偏移。
#[cfg(feature = "charset")]
fn encode_legacy(
    whatwg: &'static Encoding,
    encoding: &'static str,
    text: &str,
) -> Result<Vec<u8>, CodecError> {
    let mut encoder = whatwg.new_encoder();
    let max_len = encoder
        .max_buffer_length_from_utf8_without_replacement(text.len())
        .ok_or(CodecError::OutputTooLarge {
            operation: "text_encode_legacy",
        })?;
    let mut out = Vec::new();
    out.try_reserve_exact(max_len)
        .map_err(|_| CodecError::OutputTooLarge {
            operation: "text_encode_legacy",
        })?;
    out.resize(max_len, 0);

    let (result, read, written) =
        encoder.encode_from_utf8_without_replacement(text, &mut out, true);
    match result {
        EncoderResult::InputEmpty => {
            out.truncate(written);
            Ok(out)
        }
        EncoderResult::Unmappable(_) => Err(CodecError::TextEncodeUnmappable {
            encoding,
            position: read,
        }),
        EncoderResult::OutputFull => Err(CodecError::OutputTooLarge {
            operation: "text_encode_legacy",
        }),
    }
}

/// 使用无 BOM 处理且无替换模式执行传统字符集解码，遇到畸形字节立即报错。
#[cfg(feature = "charset")]
fn decode_legacy(
    whatwg: &'static Encoding,
    encoding: &'static str,
    bytes: &[u8],
) -> Result<String, CodecError> {
    let mut decoder = whatwg.new_decoder_without_bom_handling();
    let max_len = decoder
        .max_utf8_buffer_length_without_replacement(bytes.len())
        .ok_or(CodecError::OutputTooLarge {
            operation: "text_decode_legacy",
        })?;
    let mut out = String::new();
    out.try_reserve_exact(max_len)
        .map_err(|_| CodecError::OutputTooLarge {
            operation: "text_decode_legacy",
        })?;

    let (result, _read) = decoder.decode_to_string_without_replacement(bytes, &mut out, true);
    match result {
        DecoderResult::InputEmpty => Ok(out),
        DecoderResult::Malformed(_, _) => Err(CodecError::TextDecodeInvalid {
            encoding,
            position: None,
        }),
        DecoderResult::OutputFull => Err(CodecError::OutputTooLarge {
            operation: "text_decode_legacy",
        }),
    }
}
