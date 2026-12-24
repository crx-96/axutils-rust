//! Base64 编解码后端（`base64` crate，feature = `base64`）。

use crate::crypto::CryptoError;
use base64::{
    self as base64_backend, DecodeError, DecodeSliceError, Engine, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};

/// Base64 字母表选择。
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base64Alphabet {
    /// RFC 4648 §4 标准字母表（含 `+` 与 `/`）。
    Standard,
    /// RFC 4648 §5 URL 与文件名安全字母表（含 `-` 与 `_`）。
    UrlSafe,
}

/// 标准字母表 + 规范填充的编译期静态引擎，避免每次编解码重建 320B 查找表。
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

/// URL-safe 字母表 + 规范填充的编译期静态引擎。
const URL_SAFE_ENGINE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_encode_padding(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireCanonical)
        .with_decode_allow_trailing_bits(false),
);

/// URL-safe 字母表 + 无填充的编译期静态引擎。
const URL_SAFE_NO_PAD_ENGINE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(DecodePaddingMode::RequireNone)
        .with_decode_allow_trailing_bits(false),
);

/// Base64 编解码设置：字母表与是否包含 `=` 填充。
///
/// 编码与解码使用同一份设置；解码严格拒绝与设置不符的填充和非规范尾随比特，不做“自动探测”。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Base64Options {
    alphabet: Base64Alphabet,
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
    /// URL-safe 字母表 + 有填充。
    pub const URL_SAFE: Self = Self {
        alphabet: Base64Alphabet::UrlSafe,
        padding: true,
    };
    /// URL-safe 字母表 + 无填充。
    pub const URL_SAFE_NO_PAD: Self = Self {
        alphabet: Base64Alphabet::UrlSafe,
        padding: false,
    };

    /// 显式构造字母表与填充组合。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::crypto::{Base64Alphabet, Base64Options};
    ///
    /// let options = Base64Options::new(Base64Alphabet::UrlSafe, false);
    /// assert_eq!(options, Base64Options::URL_SAFE_NO_PAD);
    /// ```
    #[must_use]
    pub fn new(alphabet: Base64Alphabet, padding: bool) -> Self {
        Self { alphabet, padding }
    }

    /// 返回当前使用的字母表。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::crypto::{Base64Alphabet, Base64Options};
    ///
    /// assert_eq!(Base64Options::STANDARD.alphabet(), Base64Alphabet::Standard);
    /// ```
    #[must_use]
    pub fn alphabet(&self) -> Base64Alphabet {
        self.alphabet
    }

    /// 返回是否包含 `=` 填充。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::crypto::Base64Options;
    ///
    /// assert!(!Base64Options::STANDARD_NO_PAD.padding());
    /// ```
    #[must_use]
    pub fn padding(&self) -> bool {
        self.padding
    }

    /// 返回与当前字母表及填充设置对应的静态 Base64 引擎，避免重复构造解码表。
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

/// 将原始字节按指定选项编码为 Base64 字符串，先检查精确容量后流式写入 `String`。
pub(crate) fn encode(input: &[u8], options: Base64Options) -> Result<String, CryptoError> {
    let engine = options.engine();
    let encoded_len = base64_backend::encoded_len(input.len(), options.padding()).ok_or(
        CryptoError::OutputTooLarge {
            operation: "base64_encode",
        },
    )?;
    let mut out = String::new();
    out.try_reserve_exact(encoded_len)
        .map_err(|_| CryptoError::OutputTooLarge {
            operation: "base64_encode",
        })?;
    // 直接向已精确预留的 String 流式编码，省去整块预填零与二次 UTF-8 校验。
    engine.encode_string(input, &mut out);
    Ok(out)
}

pub(crate) fn decode(input: &str, options: Base64Options) -> Result<Vec<u8>, CryptoError> {
    let engine = options.engine();
    let estimate = base64_backend::decoded_len_estimate(input.len());
    let mut out = Vec::new();
    out.try_reserve_exact(estimate)
        .map_err(|_| CryptoError::OutputTooLarge {
            operation: "base64_decode",
        })?;
    out.resize(estimate, 0);
    match engine.decode_slice(input, &mut out) {
        Ok(written) => {
            out.truncate(written);
            Ok(out)
        }
        Err(DecodeSliceError::OutputSliceTooSmall) => Err(CryptoError::OutputTooLarge {
            operation: "base64_decode",
        }),
        Err(DecodeSliceError::DecodeError(e)) => Err(CryptoError::Base64Decode {
            position: decode_error_position(&e),
        }),
    }
}

fn decode_error_position(error: &DecodeError) -> Option<usize> {
    match error {
        DecodeError::InvalidByte(position, _) => Some(*position),
        DecodeError::InvalidLastSymbol { offset, .. } => Some(*offset),
        DecodeError::InvalidLength(_) | DecodeError::InvalidPadding => None,
    }
}

#[cfg(test)]
mod tests {
    use super as base64_codec;
    use super::Base64Options;

    #[test]
    fn rfc4648_test_vectors_standard_padded() {
        let cases: [(&[u8], &str); 7] = [
            (b"", ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                base64_codec::encode(input, Base64Options::STANDARD).unwrap(),
                expected
            );
            assert_eq!(
                base64_codec::decode(expected, Base64Options::STANDARD).unwrap(),
                input
            );
        }
    }

    #[test]
    fn no_pad_roundtrip() {
        let encoded = base64_codec::encode(b"foob", Base64Options::STANDARD_NO_PAD).unwrap();
        assert_eq!(encoded, "Zm9vYg");
        assert_eq!(
            base64_codec::decode(&encoded, Base64Options::STANDARD_NO_PAD).unwrap(),
            b"foob"
        );
    }

    #[test]
    fn url_safe_distinguishes_plus_slash() {
        let input: &[u8] = &[0xfb, 0xff, 0xfe];
        let std_encoded = base64_codec::encode(input, Base64Options::STANDARD).unwrap();
        let url_encoded = base64_codec::encode(input, Base64Options::URL_SAFE).unwrap();
        assert!(std_encoded.contains('+') || std_encoded.contains('/'));
        assert!(!url_encoded.contains('+') && !url_encoded.contains('/'));
        assert_eq!(
            base64_codec::decode(&url_encoded, Base64Options::URL_SAFE).unwrap(),
            input
        );
    }

    #[test]
    fn cross_alphabet_decode_is_rejected() {
        let encoded = base64_codec::encode(&[0xfb, 0xff, 0xfe], Base64Options::STANDARD).unwrap();
        assert!(base64_codec::decode(&encoded, Base64Options::URL_SAFE).is_err());
    }

    #[test]
    fn missing_required_padding_is_rejected() {
        assert!(base64_codec::decode("Zm9vYg", Base64Options::STANDARD).is_err());
    }

    #[test]
    fn unexpected_padding_in_no_pad_mode_is_rejected() {
        assert!(base64_codec::decode("Zm9vYg==", Base64Options::STANDARD_NO_PAD).is_err());
    }

    #[test]
    fn illegal_characters_and_nonzero_trailing_bits_are_rejected() {
        assert!(base64_codec::decode("Zm9v!g==", Base64Options::STANDARD).is_err());
        assert!(base64_codec::decode("Zm9vYh==", Base64Options::STANDARD).is_err());
    }

    #[test]
    fn whitespace_and_misplaced_padding_are_rejected() {
        assert!(base64_codec::decode(" Zg==", Base64Options::STANDARD).is_err());
        assert!(base64_codec::decode("Zg==\n", Base64Options::STANDARD).is_err());
        assert!(base64_codec::decode("=Zg==", Base64Options::STANDARD).is_err());
        assert!(base64_codec::decode("Z=g=", Base64Options::STANDARD).is_err());
    }
}
