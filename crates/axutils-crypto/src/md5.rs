//! MD5 遗留兼容摘要（启用 `md5` feature 后可用）。
//!
//! MD5 已存在实用碰撞攻击，**严禁**用于密码存储、数字签名、证书、防篡改校验或任何对抗性
//! 安全场景；仅适用于与遗留系统对接或非对抗性一致性标识（如内部缓存键、去重）。
//! 十六进制与字符集编码直接复用零依赖的 `axutils-codec`。

use crate::md5_backend::{Digest, Md5};
use axutils_codec::{TextEncoding, hex};

use crate::error::CryptoError;

/// 计算输入字节序列的 16 字节原始 MD5 摘要。
///
/// # Examples
///
/// ```
/// use axutils_crypto::md5::md5_bytes;
///
/// let digest = md5_bytes(b"abc");
/// assert_eq!(digest.len(), 16);
/// assert_eq!(
///     axutils_codec::hex::encode_lower_fixed(&digest),
///     "900150983cd24fb0d6963f7d28e17f72"
/// );
/// ```
#[must_use]
pub fn md5_bytes(input: impl AsRef<[u8]>) -> [u8; 16] {
    let mut hasher = Md5::new();
    hasher.update(input.as_ref());
    hasher.finalize().into()
}

/// 计算输入字节序列的 32 字符小写十六进制 MD5 摘要。
///
/// 内部复用 [`axutils_codec::hex::encode_lower_fixed`] 单次精确分配输出字符串。
///
/// # Examples
///
/// ```
/// use axutils_crypto::md5::md5_hex;
///
/// assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
/// ```
#[must_use]
pub fn md5_hex(input: impl AsRef<[u8]>) -> String {
    let digest = md5_bytes(input.as_ref());
    hex::encode_lower_fixed(&digest)
}

/// 先按 `encoding` 将 `text` 编码为字节，再计算 16 字节原始 MD5 摘要。
///
/// UTF-8 路径通过 [`TextEncoding::encode_cow`] 直接借用原始切片，不产生中间拷贝。
///
/// # Errors
///
/// 文本无法用目标字符集表示或编码缓冲区溢出时返回对应的 [`CryptoError`]。
///
/// # Examples
///
/// ```
/// use axutils_crypto::{TextEncoding, md5::md5_text};
///
/// let digest = md5_text("abc", TextEncoding::Utf8).unwrap();
/// assert_eq!(
///     axutils_codec::hex::encode_lower_fixed(&digest),
///     "900150983cd24fb0d6963f7d28e17f72"
/// );
/// ```
pub fn md5_text(text: &str, encoding: TextEncoding) -> Result<[u8; 16], CryptoError> {
    let bytes = encoding.encode_cow(text)?;
    Ok(md5_bytes(bytes.as_ref()))
}

/// 先按 `encoding` 将 `text` 编码为字节，再计算 32 字符小写十六进制 MD5 摘要。
///
/// UTF-8 路径零中间字节拷贝，十六进制编码复用 [`axutils_codec::hex::encode_lower_fixed`]。
///
/// # Errors
///
/// 文本无法用目标字符集表示或编码缓冲区溢出时返回对应的 [`CryptoError`]。
///
/// # Examples
///
/// ```
/// use axutils_crypto::{TextEncoding, md5::md5_hex_text};
///
/// assert_eq!(
///     md5_hex_text("abc", TextEncoding::Utf8).unwrap(),
///     "900150983cd24fb0d6963f7d28e17f72"
/// );
/// ```
pub fn md5_hex_text(text: &str, encoding: TextEncoding) -> Result<String, CryptoError> {
    let bytes = encoding.encode_cow(text)?;
    let digest = md5_bytes(bytes.as_ref());
    Ok(hex::encode_lower_fixed(&digest))
}
