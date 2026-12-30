//! AES-GCM 与 AES-CBC-PKCS7 加解密能力（启用 `aes` feature 后可用）。
//!
//! [`AesCipher`] 在构造期即完成 6 种变体（AES-128/192/256 × GCM / CBC-PKCS7）的轮密钥展开
//! （GCM 同时预计算 GHASH 表），每次加解密均零重复 Key Schedule 开销；实例析构时自动清零
//! 内部展开轮密钥。

mod container;
mod key;
mod mode;
mod prepared;
mod random;

use std::fmt;

#[cfg(feature = "base64")]
use axutils_codec::base64::{self as base64_codec, Base64Options};
use axutils_codec::hex;
#[cfg(feature = "global")]
use axutils_core::cell::GlobalCell;
use axutils_core::secret::Zeroizing;
use axutils_core::telemetry::{maybe_start_timer, record_operation_event};

use crate::error::CryptoError;

pub use key::{AesKey, AesKeyBits};
pub use mode::AesMode;

use prepared::PreparedAes;

/// 进程级全局 AES 加密器槽位（启用 `aes` 与 `global` feature 时可用）。
#[cfg(feature = "global")]
static GLOBAL_AES: GlobalCell<AesCipher> = GlobalCell::new();

/// 返回进程级全局 AES 加密器槽位。
///
/// 基于 [`axutils_core::cell::GlobalCell`] 实现，支持：
/// - 一次性初始化（[`GlobalCell::init`]）、热替换（[`GlobalCell::replace`]）与显式卸载清零
///   （[`GlobalCell::take`]）；
/// - 同步与异步测试作用域隔离（[`GlobalCell::with_scoped`] / [`GlobalCell::with_scoped_async`]），
///   不再存在旧版 `OnceLock` 不可卸载、测试间串味的缺陷。
///
/// 当 `take()` 或 `replace()` 移出的旧 `Arc<AesCipher>` 最后一个引用释放时，内部预展开的轮密钥
/// 与 GHASH 表会自动清零。
#[cfg(feature = "global")]
#[cfg_attr(docsrs, doc(cfg(all(feature = "aes", feature = "global"))))]
pub fn global_aes() -> &'static GlobalCell<AesCipher> {
    &GLOBAL_AES
}

/// 可独立构建与销毁的 AES 加解密实例，构造期预展开轮密钥。
///
/// `AesCipher` 消费 [`AesKey`] 并在构造期一次性展开为对应变体的轮密钥（GCM 同步预计算 GHASH
/// 乘法表），原始 [`AesKey`] 随即析构清零，后续加解密不再重复执行 Key Schedule。实例析构时
/// 底层轮密钥与 GHASH 表自动清零；不实现 `Clone`、`Copy`、`Display` 或序列化特征，也不提供
/// 读取或导出密钥字节的方法。
///
/// # Examples
///
/// ```
/// use axutils_crypto::{AesCipher, AesMode};
///
/// let cipher = AesCipher::from_key_bytes([0x00; 32], AesMode::Gcm).unwrap();
/// assert_eq!(cipher.key_bits().bit_length(), 256);
/// assert_eq!(cipher.mode(), AesMode::Gcm);
/// ```
pub struct AesCipher {
    /// 构造期预展开的 6 变体 AES 轮密钥执行引擎。
    prepared: PreparedAes,
}

impl AesCipher {
    /// 使用已校验的 [`AesKey`] 与 [`AesMode`] 构造实例并立即预展开轮密钥。
    ///
    /// 传入的 `key` 在轮密钥展开完成后立即离开作用域并清零。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_crypto::{AesCipher, AesKey, AesMode};
    ///
    /// let key = AesKey::from_bytes([0x00; 16]).unwrap();
    /// let cipher = AesCipher::new(key, AesMode::CbcPkcs7);
    /// assert_eq!(cipher.mode(), AesMode::CbcPkcs7);
    /// ```
    #[must_use]
    pub fn new(key: AesKey, mode: AesMode) -> Self {
        let prepared = PreparedAes::new(&key, mode);
        drop(key);
        Self { prepared }
    }

    /// 从 16、24 或 32 字节密钥材料构造实例并预展开轮密钥。
    ///
    /// 调用方若不再需要外部传入的密钥缓冲，应自行清零；本实例仅负责清零自身持有的展开轮密钥。
    ///
    /// # Errors
    ///
    /// `key` 长度不是 16、24 或 32 字节时返回 [`CryptoError::InvalidKeyLength`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_crypto::{AesCipher, AesMode, CryptoError};
    ///
    /// let cipher = AesCipher::from_key_bytes([0x00; 24], AesMode::Gcm).unwrap();
    /// assert_eq!(cipher.key_bits().bit_length(), 192);
    /// assert!(matches!(
    ///     AesCipher::from_key_bytes([0x00; 15], AesMode::Gcm),
    ///     Err(CryptoError::InvalidKeyLength { length: 15 })
    /// ));
    /// ```
    pub fn from_key_bytes(key: impl AsRef<[u8]>, mode: AesMode) -> Result<Self, CryptoError> {
        let started = maybe_start_timer!("axutils::crypto");
        let result = AesKey::from_bytes(key).map(|validated| Self::new(validated, mode));
        record_operation_event!("axutils::crypto", "aes_init", &result, started);
        result
    }

    /// 返回构造时固定的 AES 模式。
    #[must_use]
    pub const fn mode(&self) -> AesMode {
        self.prepared.mode()
    }

    /// 返回内部密钥的位数，不暴露密钥材料。
    #[must_use]
    pub const fn key_bits(&self) -> AesKeyBits {
        self.prepared.key_bits()
    }

    /// 使用系统随机 IV/nonce 加密，返回与 3.x 100% 兼容的前置 IV/nonce 容器。
    ///
    /// - `Gcm` 布局：`nonce (12B) || ciphertext || tag (16B)`；
    /// - `CbcPkcs7` 布局：`iv (16B) || ciphertext`（PKCS#7 填充）。
    ///
    /// # Errors
    ///
    /// 随机源不可用返回 [`CryptoError::RandomSource`]；加密失败返回 [`CryptoError::Encrypt`]；
    /// 容量计算溢出或预留失败返回 [`CryptoError::OutputTooLarge`]。
    pub fn encrypt(&self, plaintext: impl AsRef<[u8]>) -> Result<Vec<u8>, CryptoError> {
        let started = maybe_start_timer!("axutils::crypto");
        let result = container::encrypt(&self.prepared, plaintext.as_ref());
        record_operation_event!("axutils::crypto", "aes_encrypt", &result, started);
        result
    }

    /// 解密 [`Self::encrypt`] 返回的包含前置 IV/nonce 的容器。
    ///
    /// # Errors
    ///
    /// 容器长度不足返回 [`CryptoError::CiphertextTooShort`]；认证失败、填充非法、块长非 16 倍数
    /// 或密文被篡改统一返回 [`CryptoError::Decrypt`]。
    pub fn decrypt(&self, input: impl AsRef<[u8]>) -> Result<Vec<u8>, CryptoError> {
        let started = maybe_start_timer!("axutils::crypto");
        let result = container::decrypt(&self.prepared, input.as_ref());
        record_operation_event!("axutils::crypto", "aes_decrypt", &result, started);
        result
    }

    /// 使用系统随机 nonce 与附加认证数据（AAD）加密，仅支持认证加密模式（[`AesMode::Gcm`]）。
    ///
    /// `aad` 不写入输出容器，但在计算认证标签时参与完整性绑定（适用于绑定租户 ID、密钥版本、
    /// 表名或协议头防跨上下文重放）。在非认证模式（[`AesMode::CbcPkcs7`]）上调用将直接返回
    /// [`CryptoError::UnsupportedAad`]，绝不静默忽略 `aad`。
    ///
    /// # Errors
    ///
    /// 非认证模式返回 [`CryptoError::UnsupportedAad`]；其余错误语义与 [`Self::encrypt`] 一致。
    pub fn encrypt_with_aad(
        &self,
        plaintext: impl AsRef<[u8]>,
        aad: impl AsRef<[u8]>,
    ) -> Result<Vec<u8>, CryptoError> {
        let started = maybe_start_timer!("axutils::crypto");
        let result = container::encrypt_with_aad(&self.prepared, plaintext.as_ref(), aad.as_ref());
        record_operation_event!("axutils::crypto", "aes_encrypt_with_aad", &result, started);
        result
    }

    /// 使用与加密一致的附加认证数据（AAD）解密 [`Self::encrypt_with_aad`] 生成的容器。
    ///
    /// 仅支持认证加密模式（[`AesMode::Gcm`]）；`aad` 不一致、标签被篡改或密文损坏统一返回
    /// [`CryptoError::Decrypt`]。
    ///
    /// # Errors
    ///
    /// 非认证模式返回 [`CryptoError::UnsupportedAad`]；其余错误语义与 [`Self::decrypt`] 一致。
    pub fn decrypt_with_aad(
        &self,
        input: impl AsRef<[u8]>,
        aad: impl AsRef<[u8]>,
    ) -> Result<Vec<u8>, CryptoError> {
        let started = maybe_start_timer!("axutils::crypto");
        let result = container::decrypt_with_aad(&self.prepared, input.as_ref(), aad.as_ref());
        record_operation_event!("axutils::crypto", "aes_decrypt_with_aad", &result, started);
        result
    }

    /// 使用调用方显式提供的 IV/nonce 加密，仅返回不含 IV/nonce 前缀的密文主体。
    ///
    /// GCM 模式下调用方必须确保同一密钥下 `iv`/nonce 永不复用。
    ///
    /// # Errors
    ///
    /// `iv` 长度不匹配返回 [`CryptoError::InvalidIvLength`]；其余错误语义与 [`Self::encrypt`] 一致。
    pub fn encrypt_with_iv(
        &self,
        plaintext: impl AsRef<[u8]>,
        iv: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let started = maybe_start_timer!("axutils::crypto");
        let result = container::encrypt_explicit_iv(&self.prepared, plaintext.as_ref(), iv);
        record_operation_event!("axutils::crypto", "aes_encrypt_with_iv", &result, started);
        result
    }

    /// 使用调用方显式提供的 IV/nonce 解密不含前置 IV/nonce 的密文主体。
    ///
    /// # Errors
    ///
    /// `iv` 长度不匹配返回 [`CryptoError::InvalidIvLength`]；主体过短返回
    /// [`CryptoError::CiphertextTooShort`]；校验或解密失败返回 [`CryptoError::Decrypt`]。
    pub fn decrypt_with_iv(
        &self,
        ciphertext: impl AsRef<[u8]>,
        iv: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let started = maybe_start_timer!("axutils::crypto");
        let result = container::decrypt_explicit_iv(&self.prepared, ciphertext.as_ref(), iv);
        record_operation_event!("axutils::crypto", "aes_decrypt_with_iv", &result, started);
        result
    }

    /// 使用随机 IV/nonce 加密并将完整容器编码为小写十六进制字符串（复用 `axutils-codec`）。
    ///
    /// 中间二进制容器在返回前由 `Zeroizing` 自动清零。
    ///
    /// # Errors
    ///
    /// 除十六进制编码可能返回 [`CryptoError::OutputTooLarge`] 外，错误语义与 [`Self::encrypt`] 一致。
    pub fn encrypt_hex(&self, plaintext: impl AsRef<[u8]>) -> Result<String, CryptoError> {
        let ciphertext = Zeroizing::new(self.encrypt(plaintext)?);
        Ok(hex::encode_lower(ciphertext.as_slice())?)
    }

    /// 解码大小写十六进制容器并解密（复用 `axutils-codec`）。
    ///
    /// 解码得到的中间密文在返回前由 `Zeroizing` 自动清零。
    ///
    /// # Errors
    ///
    /// 十六进制格式非法返回 [`CryptoError::Codec`]；其余错误语义与 [`Self::decrypt`] 一致。
    pub fn decrypt_hex(&self, input: &str) -> Result<Vec<u8>, CryptoError> {
        let ciphertext = Zeroizing::new(hex::decode(input)?);
        self.decrypt(ciphertext.as_slice())
    }

    /// 使用随机 IV/nonce 加密并按 `options` 编码完整容器为 Base64 字符串（需同时启用 `aes` 与 `base64`）。
    ///
    /// 中间二进制容器在返回前由 `Zeroizing` 自动清零。
    ///
    /// # Errors
    ///
    /// 除 Base64 编码可能返回 [`CryptoError::OutputTooLarge`] 外，错误语义与 [`Self::encrypt`] 一致。
    #[cfg(all(feature = "aes", feature = "base64"))]
    #[cfg_attr(docsrs, doc(cfg(all(feature = "aes", feature = "base64"))))]
    pub fn encrypt_base64(
        &self,
        plaintext: impl AsRef<[u8]>,
        options: Base64Options,
    ) -> Result<String, CryptoError> {
        let ciphertext = Zeroizing::new(self.encrypt(plaintext)?);
        Ok(base64_codec::encode(ciphertext.as_slice(), options)?)
    }

    /// 按 `options` 严格解码 Base64 容器并解密（需同时启用 `aes` 与 `base64`）。
    ///
    /// 解码得到的中间密文在返回前由 `Zeroizing` 自动清零。
    ///
    /// # Errors
    ///
    /// Base64 输入非法返回 [`CryptoError::Codec`]；其余错误语义与 [`Self::decrypt`] 一致。
    #[cfg(all(feature = "aes", feature = "base64"))]
    #[cfg_attr(docsrs, doc(cfg(all(feature = "aes", feature = "base64"))))]
    pub fn decrypt_base64(
        &self,
        input: &str,
        options: Base64Options,
    ) -> Result<Vec<u8>, CryptoError> {
        let ciphertext = Zeroizing::new(base64_codec::decode(input, options)?);
        self.decrypt(ciphertext.as_slice())
    }
}

impl fmt::Debug for AesCipher {
    /// 仅展示密钥位数与加密模式，绝不暴露任何轮密钥或密钥字节。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AesCipher")
            .field("key_bits", &self.key_bits())
            .field("mode", &self.mode())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::{AesCipher, AesKey, AesKeyBits, AesMode, container, random};
    use crate::error::CryptoError;

    #[test]
    fn fill_random_supports_iv_and_key_lengths() {
        for len in [12, 16, 24, 32] {
            let mut buf = vec![0u8; len];
            random::fill_random(&mut buf).unwrap();
            assert_eq!(buf.len(), len);
        }
    }

    #[test]
    fn random_source_failures_map_to_random_source() {
        fn fail(_: &mut [u8]) -> Result<(), CryptoError> {
            Err(CryptoError::RandomSource)
        }

        assert!(matches!(
            AesKey::generate_with_random(AesKeyBits::Aes256, fail),
            Err(CryptoError::RandomSource)
        ));
        let cipher = AesCipher::from_key_bytes([0u8; 16], AesMode::Gcm).unwrap();
        assert!(matches!(
            container::encrypt_with_random(&cipher.prepared, b"payload", fail),
            Err(CryptoError::RandomSource)
        ));
    }

    #[test]
    fn random_container_prefix_and_body_match_explicit_iv_at_block_boundaries() {
        for mode in [AesMode::Gcm, AesMode::CbcPkcs7] {
            let cipher = AesCipher::from_key_bytes([0u8; 16], mode).unwrap();
            for len in [0, 15, 16, 17, 4097] {
                let plaintext = vec![0xab; len];
                let iv = vec![0x34; mode.iv_length()];
                let expected = cipher.encrypt_with_iv(&plaintext, &iv).unwrap();
                let ciphertext =
                    container::encrypt_with_random(&cipher.prepared, &plaintext, |out| {
                        assert_eq!(out.len(), iv.len());
                        out.copy_from_slice(&iv);
                        Ok(())
                    })
                    .unwrap();
                let (stored_iv, body) = ciphertext.split_at(iv.len());
                assert_eq!(stored_iv, iv);
                assert_eq!(body, expected);
            }
        }
    }
}
