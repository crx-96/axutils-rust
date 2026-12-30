//! SHA-256 单次与流式增量摘要（启用 `sha256` feature 后可用）。
//!
//! 十六进制编码直接复用零外部依赖的 [`axutils_codec::hex::encode_lower_fixed`]，
//! 单次精确分配 64 字节小写十六进制字符串。

use std::fmt;

use axutils_codec::hex;

use crate::sha2_backend::{Digest, Sha256};

/// 计算输入字节序列的 32 字节原始 SHA-256 摘要。
///
/// # Examples
///
/// ```
/// use axutils_crypto::sha256::sha256_bytes;
///
/// let digest = sha256_bytes(b"abc");
/// assert_eq!(
///     axutils_codec::hex::encode_lower_fixed(&digest),
///     "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
/// );
/// ```
#[must_use]
pub fn sha256_bytes(input: impl AsRef<[u8]>) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(input.as_ref());
    hasher.finalize().into()
}

/// 计算输入字节序列的 64 字符小写十六进制 SHA-256 摘要。
///
/// # Examples
///
/// ```
/// use axutils_crypto::sha256::sha256_hex;
///
/// assert_eq!(
///     sha256_hex("abc"),
///     "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
/// );
/// ```
#[must_use]
pub fn sha256_hex(input: impl AsRef<[u8]>) -> String {
    let digest = sha256_bytes(input.as_ref());
    hex::encode_lower_fixed(&digest)
}

/// 流式增量 SHA-256 哈希计算器，适合大文件分块读写边算。
///
/// `Debug` 输出保持脱敏，不暴露内部哈希状态。
///
/// # Examples
///
/// ```
/// use axutils_crypto::sha256::Sha256Hasher;
///
/// let mut hasher = Sha256Hasher::new();
/// hasher.update(b"ab");
/// hasher.update(b"c");
/// assert_eq!(
///     hasher.finalize_hex(),
///     "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
/// );
/// ```
#[derive(Clone, Default)]
pub struct Sha256Hasher {
    inner: Sha256,
}

impl Sha256Hasher {
    /// 创建初始状态的流式 SHA-256 计算器。
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Sha256::new(),
        }
    }

    /// 增量写入一段待摘要字节。
    pub fn update(&mut self, data: impl AsRef<[u8]>) {
        self.inner.update(data.as_ref());
    }

    /// 结束计算并返回 32 字节原始 SHA-256 摘要。
    #[must_use]
    pub fn finalize(self) -> [u8; 32] {
        self.inner.finalize().into()
    }

    /// 结束计算并返回 64 字符小写十六进制 SHA-256 摘要。
    #[must_use]
    pub fn finalize_hex(self) -> String {
        let digest = self.finalize();
        hex::encode_lower_fixed(&digest)
    }
}

impl fmt::Debug for Sha256Hasher {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Sha256Hasher(..)")
    }
}
