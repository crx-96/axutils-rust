//! HMAC-SHA256 消息认证码与恒定时间标签校验（启用 `hmac` feature 后可用）。
//!
//! 密钥由 [`HmacSha256Key`] 封装，底层使用 `Zeroizing<Vec<u8>>` 并在析构时自动清零，
//! `Debug` 恒输出 `[REDACTED]`，绝不回显密钥字节。

use std::fmt;

use axutils_codec::hex;
use axutils_core::secret::{ZeroizeOnDrop, Zeroizing};

use crate::error::CryptoError;
use crate::hmac_backend::{Hmac, KeyInit, Mac};
use crate::sha2_backend::Sha256;

/// 经过非空校验、析构自动清零且 `Debug` 全脱敏的 HMAC-SHA256 密钥材料。
#[derive(Clone)]
pub struct HmacSha256Key {
    bytes: Zeroizing<Vec<u8>>,
}

impl ZeroizeOnDrop for HmacSha256Key {}

impl HmacSha256Key {
    /// 从原始字节构造 HMAC-SHA256 密钥；空字节切片将返回 [`CryptoError::EmptyHmacKey`]。
    ///
    /// # Errors
    ///
    /// 当 `bytes` 为空时返回 [`CryptoError::EmptyHmacKey`]；缓冲区预留失败时返回
    /// [`CryptoError::OutputTooLarge`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_crypto::hmac::HmacSha256Key;
    ///
    /// let key = HmacSha256Key::from_bytes(b"super-secret-key").unwrap();
    /// assert_eq!(format!("{key:?}"), "HmacSha256Key([REDACTED])");
    /// assert!(HmacSha256Key::from_bytes(b"").is_err());
    /// ```
    pub fn from_bytes(bytes: impl AsRef<[u8]>) -> Result<Self, CryptoError> {
        let slice = bytes.as_ref();
        if slice.is_empty() {
            return Err(CryptoError::EmptyHmacKey);
        }
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(slice.len())
            .map_err(|_| CryptoError::OutputTooLarge {
                operation: "hmac_sha256_key",
            })?;
        owned.extend_from_slice(slice);
        Ok(Self {
            bytes: Zeroizing::new(owned),
        })
    }
}

impl fmt::Debug for HmacSha256Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("HmacSha256Key([REDACTED])")
    }
}

/// 流式 HMAC-SHA256 计算与恒定时间校验器。
///
/// 底层 `Hmac<Sha256>` 已启用 `hmac/zeroize` 与 `sha2/zeroize`，析构时自动擦除派生密钥
/// 状态（`ipad`/`opad` 哈希核心）；`Debug` 输出恒脱敏，绝不暴露内部密钥状态。
pub struct HmacSha256 {
    inner: Hmac<Sha256>,
}

impl ZeroizeOnDrop for HmacSha256 {}

const _: fn() = || {
    fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}
    // `hmac/zeroize` 与 `sha2/zeroize` 开启 `digest/zeroize`，确保底层 `Sha256`（ipad/opad 核心状态）
    // 与 `CtOutput` 在析构时自动擦除；此处用编译期断言锁住该特性不被误删。
    assert_zeroize_on_drop::<Sha256>();
    assert_zeroize_on_drop::<HmacSha256Key>();
    assert_zeroize_on_drop::<HmacSha256>();
};

impl HmacSha256 {
    /// 使用已校验的非空密钥构造流式 HMAC-SHA256 实例。
    #[must_use]
    pub fn new(key: &HmacSha256Key) -> Self {
        // RFC 2104 / HMAC-SHA256 接受任意长度字节密钥，new_from_slice 恒成功。
        let inner = Hmac::<Sha256>::new_from_slice(key.bytes.as_slice())
            .expect("HMAC-SHA256 accepts keys of any length");
        Self { inner }
    }

    /// 增量写入消息字节。
    pub fn update(&mut self, data: impl AsRef<[u8]>) {
        self.inner.update(data.as_ref());
    }

    /// 先写入 `u64` 大端字节长度前缀再写入 `data`，消除变长字段拼接歧义。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_crypto::hmac::{HmacSha256, HmacSha256Key};
    ///
    /// let key = HmacSha256Key::from_bytes(b"secret").unwrap();
    /// let mut a = HmacSha256::new(&key);
    /// a.update_len_prefixed(b"ab");
    /// a.update_len_prefixed(b"c");
    ///
    /// let mut b = HmacSha256::new(&key);
    /// b.update_len_prefixed(b"a");
    /// b.update_len_prefixed(b"bc");
    ///
    /// assert_ne!(a.finalize(), b.finalize());
    /// ```
    pub fn update_len_prefixed(&mut self, data: impl AsRef<[u8]>) {
        let slice = data.as_ref();
        self.inner.update(&(slice.len() as u64).to_be_bytes());
        self.inner.update(slice);
    }

    /// 结束计算并返回 32 字节 HMAC-SHA256 认证标签。
    #[must_use]
    pub fn finalize(self) -> [u8; 32] {
        self.inner.finalize().into_bytes().into()
    }

    /// 使用恒定时间比较校验计算结果是否与 `expected_tag` 完全一致。
    #[must_use]
    pub fn verify_slice(self, expected_tag: &[u8]) -> bool {
        self.inner.verify_slice(expected_tag).is_ok()
    }
}

impl fmt::Debug for HmacSha256 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("HmacSha256([REDACTED])")
    }
}

/// 一次性计算单段数据的 32 字节 HMAC-SHA256 认证标签。
#[must_use]
pub fn hmac_sha256(key: &HmacSha256Key, data: impl AsRef<[u8]>) -> [u8; 32] {
    let mut mac = HmacSha256::new(key);
    mac.update(data);
    mac.finalize()
}

/// 一次性计算并以恒定时间校验单段数据的 HMAC-SHA256 认证标签。
#[must_use]
pub fn verify_hmac_sha256(
    key: &HmacSha256Key,
    data: impl AsRef<[u8]>,
    expected_tag: &[u8],
) -> bool {
    let mut mac = HmacSha256::new(key);
    mac.update(data);
    mac.verify_slice(expected_tag)
}

/// 一次性计算单段数据的 HMAC-SHA256 小写十六进制认证标签（64 字节 ASCII）。
///
/// # Examples
///
/// ```
/// use axutils_crypto::hmac::{HmacSha256Key, hmac_sha256_hex, verify_hmac_sha256_hex};
///
/// let key = HmacSha256Key::from_bytes(b"webhook-secret").unwrap();
/// let sig = hmac_sha256_hex(&key, b"payload");
/// assert_eq!(sig.len(), 64);
/// assert!(verify_hmac_sha256_hex(&key, b"payload", &sig).unwrap());
/// ```
#[must_use]
pub fn hmac_sha256_hex(key: &HmacSha256Key, data: impl AsRef<[u8]>) -> String {
    let tag = Zeroizing::new(hmac_sha256(key, data));
    hex::encode_lower_fixed(&tag)
}

/// 解析 64 字节十六进制 HMAC-SHA256 标签并以恒定时间校验（零堆分配，支持大小写十六进制）。
///
/// # Errors
///
/// 当 `expected_hex` 长度不为 64 字节或包含非十六进制字符时返回 [`CryptoError::Codec`]。
pub fn verify_hmac_sha256_hex(
    key: &HmacSha256Key,
    data: impl AsRef<[u8]>,
    expected_hex: &str,
) -> Result<bool, CryptoError> {
    let expected = Zeroizing::new(hex::decode_fixed::<32>(expected_hex)?);
    Ok(verify_hmac_sha256(key, data, expected.as_slice()))
}
