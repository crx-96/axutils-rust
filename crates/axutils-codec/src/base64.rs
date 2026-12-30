//! RFC 4648 Base64 严格编解码（启用 `base64` feature 后可用）。
//!
//! 内部在编译期预构 4 个静态 `GeneralPurpose` 引擎（标准/URL 安全 × 规范填充/无填充），
//! 避免每次调用重建解码查找表；解码严格拒绝空白、跨字母表字符、错误填充及非规范尾随比特。

use base64::{
    self as backend, DecodeError, DecodeSliceError, Engine, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};

use crate::{error::CodecError, text::TextEncoding};

/// Base64 字母表选项。
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Base64Alphabet {
    /// RFC 4648 §4 标准字母表（使用 `+` 与 `/`）。
    Standard,
    /// RFC 4648 §5 URL 与文件名安全字母表（使用 `-` 与 `_`）。
    UrlSafe,
}

/// 标准字母表 + 规范填充的编译期静态引擎。
const STANDARD_ENGINE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_encode_padding(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireCanonical)
        .with_decode_allow_trailing_bits(false),
);

/// 标准字母表 + 无填充的编译期静态引擎。
const STANDARD_NO_PAD_ENGINE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(DecodePaddingMode::RequireNone)
        .with_decode_allow_trailing_bits(false),
);

/// URL 安全字母表 + 规范填充的编译期静态引擎。
const URL_SAFE_ENGINE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_encode_padding(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireCanonical)
        .with_decode_allow_trailing_bits(false),
);

/// URL 安全字母表 + 无填充的编译期静态引擎。
const URL_SAFE_NO_PAD_ENGINE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(DecodePaddingMode::RequireNone)
        .with_decode_allow_trailing_bits(false),
);

/// Base64 编解码配置：字母表与是否使用 `=` 填充。
///
/// 编解码必须显式传入同一份配置；解码阶段不做任何自动探测或宽松容错。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Base64Options {
    /// 字母表种类。
    alphabet: Base64Alphabet,
    /// 是否输出并强制要求规范 `=` 填充。
    padding: bool,
}

impl Base64Options {
    /// 标准字母表 + 有填充。
    pub const STANDARD: Self = Self {
        alphabet: Base64Alphabet::Standard,
        padding: true,
    };
    /// 标准字母表 + 无填充。
    pub const STANDARD_NO_PAD: Self = Self {
        alphabet: Base64Alphabet::Standard,
        padding: false,
    };
    /// URL 安全字母表 + 有填充。
    pub const URL_SAFE: Self = Self {
        alphabet: Base64Alphabet::UrlSafe,
        padding: true,
    };
    /// URL 安全字母表 + 无填充。
    pub const URL_SAFE_NO_PAD: Self = Self {
        alphabet: Base64Alphabet::UrlSafe,
        padding: false,
    };

    /// 显式构造字母表与填充开关组合。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_codec::base64::{Base64Alphabet, Base64Options};
    ///
    /// assert_eq!(
    ///     Base64Options::new(Base64Alphabet::UrlSafe, false),
    ///     Base64Options::URL_SAFE_NO_PAD
    /// );
    /// ```
    #[must_use]
    pub const fn new(alphabet: Base64Alphabet, padding: bool) -> Self {
        Self { alphabet, padding }
    }

    /// 返回当前配置的字母表。
    #[must_use]
    pub const fn alphabet(&self) -> Base64Alphabet {
        self.alphabet
    }

    /// 返回当前配置是否启用 `=` 填充。
    #[must_use]
    pub const fn padding(&self) -> bool {
        self.padding
    }

    /// 选择当前配置对应的编译期静态引擎引用。
    #[inline]
    fn engine(&self) -> &'static GeneralPurpose {
        match (self.alphabet, self.padding) {
            (Base64Alphabet::Standard, true) => &STANDARD_ENGINE,
            (Base64Alphabet::Standard, false) => &STANDARD_NO_PAD_ENGINE,
            (Base64Alphabet::UrlSafe, true) => &URL_SAFE_ENGINE,
            (Base64Alphabet::UrlSafe, false) => &URL_SAFE_NO_PAD_ENGINE,
        }
    }
}

/// 将原始字节按 `options` 编码为 Base64 字符串。
///
/// 编码前精确检查并预留输出容量，直接向 `String` 流式写入以避免预填零和二次 UTF-8 扫描。
///
/// # Errors
///
/// 输出长度计算溢出或无法预留精确容量时返回 [`CodecError::OutputTooLarge`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::base64::{self, Base64Options};
///
/// assert_eq!(base64::encode("foobar", Base64Options::STANDARD).unwrap(), "Zm9vYmFy");
/// ```
pub fn encode(input: impl AsRef<[u8]>, options: Base64Options) -> Result<String, CodecError> {
    let mut out = String::new();
    encode_into(input, options, &mut out)?;
    Ok(out)
}

/// 将原始字节按 `options` 编码并追加写入调用方已有字符串缓冲 `output`，复用缓冲区减少分配。
///
/// 写入前检查精确编码长度并调用 `try_reserve`；失败时不修改 `output`。
///
/// # Errors
///
/// 输出长度计算溢出或无法为 `output` 预留足够容量时返回 [`CodecError::OutputTooLarge`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::base64::{self, Base64Options};
///
/// let mut buf = String::from("b64:");
/// base64::encode_into(b"foobar", Base64Options::STANDARD, &mut buf).unwrap();
/// assert_eq!(buf, "b64:Zm9vYmFy");
/// ```
pub fn encode_into(
    input: impl AsRef<[u8]>,
    options: Base64Options,
    output: &mut String,
) -> Result<(), CodecError> {
    let bytes = input.as_ref();
    let encoded_len =
        backend::encoded_len(bytes.len(), options.padding()).ok_or(CodecError::OutputTooLarge {
            operation: "base64_encode",
        })?;
    output
        .try_reserve(encoded_len)
        .map_err(|_| CodecError::OutputTooLarge {
            operation: "base64_encode",
        })?;
    options.engine().encode_string(bytes, output);
    Ok(())
}

/// 先按 `encoding` 将 `text` 编码为字节，再按 `options` 编码为 Base64 字符串。
///
/// UTF-8 路径通过 [`TextEncoding::encode_cow`] 直接借用原始切片，不产生中间拷贝。
///
/// # Errors
///
/// 文本编码失败或输出缓冲区溢出时返回对应的 [`CodecError`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::{TextEncoding, base64::{self, Base64Options}};
///
/// let encoded = base64::encode_text("foobar", TextEncoding::Utf8, Base64Options::STANDARD).unwrap();
/// assert_eq!(encoded, "Zm9vYmFy");
/// ```
pub fn encode_text(
    text: &str,
    encoding: TextEncoding,
    options: Base64Options,
) -> Result<String, CodecError> {
    let bytes = encoding.encode_cow(text)?;
    encode(bytes.as_ref(), options)
}

/// 按 `options` 严格解码 Base64 字符串为原始字节。
///
/// 仅提取错误发生的输入字节偏移，不透传包含非法字符字节的上游 [`DecodeError`]。
///
/// # Errors
///
/// - 无法预留解码缓冲区时返回 [`CodecError::OutputTooLarge`]；
/// - 输入不符合字母表、填充或尾随比特规则时返回 [`CodecError::Base64Decode`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::base64::{self, Base64Options};
///
/// assert_eq!(base64::decode("Zm9vYmFy", Base64Options::STANDARD).unwrap(), b"foobar");
/// assert!(base64::decode("Zm9vYg==", Base64Options::STANDARD_NO_PAD).is_err());
/// ```
pub fn decode(input: &str, options: Base64Options) -> Result<Vec<u8>, CodecError> {
    let mut out = Vec::new();
    decode_into(input, options, &mut out)?;
    Ok(out)
}

/// 按 `options` 严格解码 Base64 字符串并追加写入调用方已有字节缓冲 `output`，返回本次写入字节数。
///
/// 若解码或容量预留失败，`output` 会回滚至调用前长度，绝不残留未完成或零填充字节。
///
/// # Errors
///
/// - 无法预留解码缓冲区时返回 [`CodecError::OutputTooLarge`]；
/// - 输入不符合字母表、填充或尾随比特规则时返回 [`CodecError::Base64Decode`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::base64::{self, Base64Options};
///
/// let mut buf = b"prefix:".to_vec();
/// let written = base64::decode_into("Zm9vYmFy", Base64Options::STANDARD, &mut buf).unwrap();
/// assert_eq!(written, 6);
/// assert_eq!(buf, b"prefix:foobar");
/// ```
pub fn decode_into(
    input: &str,
    options: Base64Options,
    output: &mut Vec<u8>,
) -> Result<usize, CodecError> {
    let estimate = backend::decoded_len_estimate(input.len());
    let start = output.len();
    output
        .try_reserve(estimate)
        .map_err(|_| CodecError::OutputTooLarge {
            operation: "base64_decode",
        })?;
    let end = start
        .checked_add(estimate)
        .ok_or(CodecError::OutputTooLarge {
            operation: "base64_decode",
        })?;
    output.resize(end, 0);

    match options.engine().decode_slice(input, &mut output[start..]) {
        Ok(written) => {
            output.truncate(start + written);
            Ok(written)
        }
        Err(DecodeSliceError::OutputSliceTooSmall) => {
            output.truncate(start);
            Err(CodecError::OutputTooLarge {
                operation: "base64_decode",
            })
        }
        Err(DecodeSliceError::DecodeError(error)) => {
            output.truncate(start);
            Err(CodecError::Base64Decode {
                position: decode_error_position(&error),
            })
        }
    }
}

/// 按 `options` 严格解码 Base64 字符串，再按 `encoding` 解码为文本。
///
/// UTF-8 路径通过 [`TextEncoding::decode_vec`] 原地复用解码缓冲区，消除二次分配。
///
/// # Errors
///
/// Base64 解码失败返回 [`CodecError::Base64Decode`]；文本解码失败返回
/// [`CodecError::TextDecodeInvalid`]；容量失败返回 [`CodecError::OutputTooLarge`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::{TextEncoding, base64::{self, Base64Options}};
///
/// let text = base64::decode_text("Zm9vYmFy", TextEncoding::Utf8, Base64Options::STANDARD).unwrap();
/// assert_eq!(text, "foobar");
/// ```
pub fn decode_text(
    input: &str,
    encoding: TextEncoding,
    options: Base64Options,
) -> Result<String, CodecError> {
    let bytes = decode(input, options)?;
    encoding.decode_vec(bytes)
}

/// 仅从底层 `DecodeError` 中提取脱敏后的输入偏移位置，丢弃非法字节本身。
fn decode_error_position(error: &DecodeError) -> Option<usize> {
    match error {
        DecodeError::InvalidByte(position, _) => Some(*position),
        DecodeError::InvalidLastSymbol { offset, .. } => Some(*offset),
        DecodeError::InvalidLength(_) | DecodeError::InvalidPadding => None,
    }
}
