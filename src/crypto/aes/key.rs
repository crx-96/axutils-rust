//! AES 密钥类型和密钥长度。

use std::fmt;

use ::zeroize::Zeroize;

use crate::crypto::CryptoError;

use super::random;

/// AES 密钥长度。
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AesKeyBits {
    /// AES-128（16 字节密钥）。
    Aes128,
    /// AES-192（24 字节密钥）。
    Aes192,
    /// AES-256（32 字节密钥）。
    Aes256,
}

impl AesKeyBits {
    /// 返回密钥长度（比特）。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::crypto::AesKeyBits;
    ///
    /// assert_eq!(AesKeyBits::Aes256.bit_length(), 256);
    /// ```
    #[must_use]
    pub fn bit_length(&self) -> usize {
        match self {
            Self::Aes128 => 128,
            Self::Aes192 => 192,
            Self::Aes256 => 256,
        }
    }

    /// 返回密钥长度（字节）。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::crypto::AesKeyBits;
    ///
    /// assert_eq!(AesKeyBits::Aes256.byte_length(), 32);
    /// ```
    #[must_use]
    pub fn byte_length(&self) -> usize {
        self.bit_length() / 8
    }
}

/// AES 密钥的定长内部存储，用枚举变体静态保证密钥长度与有效字节一致。
enum KeyStorage {
    /// AES-128 的 16 字节密钥。
    Aes128([u8; 16]),
    /// AES-192 的 24 字节密钥。
    Aes192([u8; 24]),
    /// AES-256 的 32 字节密钥。
    Aes256([u8; 32]),
}

/// AES 密钥的定长只读借用视图，供 GCM/CBC 原语免长度复检直接初始化后端。
pub(super) enum KeyBytes<'a> {
    /// AES-128 的 16 字节只读引用。
    Aes128(&'a [u8; 16]),
    /// AES-192 的 24 字节只读引用。
    Aes192(&'a [u8; 24]),
    /// AES-256 的 32 字节只读引用。
    Aes256(&'a [u8; 32]),
}

/// AES 对称密钥。
///
/// `Debug` 只输出密钥位数，不输出密钥字节；`Drop` 时清零内部缓冲区；不实现 `Display`、
/// `Clone` 或任何序列化 trait，也不提供导出密钥字节的公开方法。
pub struct AesKey {
    /// 定长密钥字节存储，析构时按变体擦除。
    storage: KeyStorage,
}

impl AesKey {
    /// 从字节构造密钥；长度必须是 16、24 或 32 字节。
    ///
    /// # Errors
    ///
    /// 长度不满足要求时返回 [`CryptoError::InvalidKeyLength`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::crypto::AesKey;
    ///
    /// let key = AesKey::from_bytes([0x00; 16]).unwrap();
    /// assert_eq!(key.bits().byte_length(), 16);
    /// assert!(AesKey::from_bytes([0x00; 15]).is_err());
    /// ```
    pub fn from_bytes(key: impl AsRef<[u8]>) -> Result<Self, CryptoError> {
        let key = key.as_ref();
        let storage = if let Ok(bytes) = <[u8; 16]>::try_from(key) {
            KeyStorage::Aes128(bytes)
        } else if let Ok(bytes) = <[u8; 24]>::try_from(key) {
            KeyStorage::Aes192(bytes)
        } else if let Ok(bytes) = <[u8; 32]>::try_from(key) {
            KeyStorage::Aes256(bytes)
        } else {
            return Err(CryptoError::InvalidKeyLength { length: key.len() });
        };
        Ok(Self { storage })
    }

    /// 使用操作系统随机源生成新密钥。
    ///
    /// # Errors
    ///
    /// 操作系统随机源不可用时返回 [`CryptoError::RandomSource`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::crypto::{AesKey, AesKeyBits};
    ///
    /// let key = AesKey::generate(AesKeyBits::Aes256).unwrap();
    /// assert_eq!(key.bits(), AesKeyBits::Aes256);
    /// ```
    pub fn generate(bits: AesKeyBits) -> Result<Self, CryptoError> {
        Self::generate_with_random(bits, random::fill_random)
    }

    /// 通过可注入随机源在栈上就地填充密钥字节，失败时清零已写入内容且不经堆分配。
    pub(super) fn generate_with_random<F>(
        bits: AesKeyBits,
        mut source: F,
    ) -> Result<Self, CryptoError>
    where
        F: FnMut(&mut [u8]) -> Result<(), CryptoError>,
    {
        let mut key = Self {
            storage: match bits {
                AesKeyBits::Aes128 => KeyStorage::Aes128([0u8; 16]),
                AesKeyBits::Aes192 => KeyStorage::Aes192([0u8; 24]),
                AesKeyBits::Aes256 => KeyStorage::Aes256([0u8; 32]),
            },
        };
        let target = match &mut key.storage {
            KeyStorage::Aes128(bytes) => bytes.as_mut_slice(),
            KeyStorage::Aes192(bytes) => bytes.as_mut_slice(),
            KeyStorage::Aes256(bytes) => bytes.as_mut_slice(),
        };
        // 若随机源失败，key 离开作用域时由 Drop 自动清零缓冲区。
        source(target)?;
        Ok(key)
    }

    /// 返回密钥长度。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::crypto::{AesKey, AesKeyBits};
    ///
    /// let key = AesKey::from_bytes([0x00; 24]).unwrap();
    /// assert_eq!(key.bits(), AesKeyBits::Aes192);
    /// ```
    #[must_use]
    pub fn bits(&self) -> AesKeyBits {
        match self.storage {
            KeyStorage::Aes128(_) => AesKeyBits::Aes128,
            KeyStorage::Aes192(_) => AesKeyBits::Aes192,
            KeyStorage::Aes256(_) => AesKeyBits::Aes256,
        }
    }

    /// 返回与当前密钥长度绑定的定长只读切片引用。
    pub(super) fn key_bytes(&self) -> KeyBytes<'_> {
        match &self.storage {
            KeyStorage::Aes128(bytes) => KeyBytes::Aes128(bytes),
            KeyStorage::Aes192(bytes) => KeyBytes::Aes192(bytes),
            KeyStorage::Aes256(bytes) => KeyBytes::Aes256(bytes),
        }
    }
}

impl fmt::Debug for AesKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AesKey")
            .field("bits", &self.bits())
            .finish()
    }
}

impl Drop for AesKey {
    fn drop(&mut self) {
        match &mut self.storage {
            KeyStorage::Aes128(bytes) => bytes.zeroize(),
            KeyStorage::Aes192(bytes) => bytes.zeroize(),
            KeyStorage::Aes256(bytes) => bytes.zeroize(),
        }
    }
}
