//! 构造期预展开的 6 变体 AES 轮密钥后端（GCM × 3 + CBC × 3）。
//!
//! 本模块在 [`PreparedAes::new`] 阶段一次性完成全部 Key Schedule（及 GCM 模式的 GHASH
//! 乘法表预计算），彻底消除每次加解密重复展开轮密钥的开销。底层 `aes`、`aes-gcm` 与 `cbc`
//! 均已启用 `zeroize` feature，因此在 [`PreparedAes`] 析构时会自动清零轮密钥与 GHASH 表。

use aes_gcm::{
    AeadInOut, AesGcm, KeyInit,
    aead::consts::{U12, U16},
};
use axutils_core::secret::Zeroize;
use cbc::cipher::{
    BlockCipherDecrypt, BlockCipherEncrypt, BlockModeDecrypt, BlockModeEncrypt, InnerIvInit,
    block_padding::Pkcs7,
};

use crate::{
    aes_backend::{Aes128, Aes192, Aes256},
    error::CryptoError,
};

use super::{AesKey, AesKeyBits, AesMode, key::KeyBytes};

/// 构造期已完成轮密钥预展开的 6 变体 AES 内部执行引擎。
///
/// 所有变体均为只读复用（`&self`），天然满足 `Send + Sync` 且无锁并发安全；析构时依赖底层
/// `aes` / `aes-gcm` 的 `ZeroizeOnDrop` 实现自动擦除展开后的轮密钥与 GHASH 状态。
pub(super) enum PreparedAes {
    /// AES-128-GCM（预展开轮密钥 + GHASH 表）。
    Gcm128(AesGcm<Aes128, U12>),
    /// AES-192-GCM（预展开轮密钥 + GHASH 表）。
    Gcm192(AesGcm<Aes192, U12>),
    /// AES-256-GCM（预展开轮密钥 + GHASH 表）。
    Gcm256(AesGcm<Aes256, U12>),
    /// AES-128-CBC-PKCS7（预展开加密/解密轮密钥）。
    Cbc128(Aes128),
    /// AES-192-CBC-PKCS7（预展开加密/解密轮密钥）。
    Cbc192(Aes192),
    /// AES-256-CBC-PKCS7（预展开加密/解密轮密钥）。
    Cbc256(Aes256),
}

impl PreparedAes {
    /// 从已校验长度的 [`AesKey`] 与 [`AesMode`] 一次性预展开轮密钥。
    pub(super) fn new(key: &AesKey, mode: AesMode) -> Self {
        match (mode, key.key_bytes()) {
            (AesMode::Gcm, KeyBytes::Aes128(bytes)) => {
                Self::Gcm128(AesGcm::<Aes128, U12>::new(bytes.into()))
            }
            (AesMode::Gcm, KeyBytes::Aes192(bytes)) => {
                Self::Gcm192(AesGcm::<Aes192, U12>::new(bytes.into()))
            }
            (AesMode::Gcm, KeyBytes::Aes256(bytes)) => {
                Self::Gcm256(AesGcm::<Aes256, U12>::new(bytes.into()))
            }
            (AesMode::CbcPkcs7, KeyBytes::Aes128(bytes)) => Self::Cbc128(Aes128::new(bytes.into())),
            (AesMode::CbcPkcs7, KeyBytes::Aes192(bytes)) => Self::Cbc192(Aes192::new(bytes.into())),
            (AesMode::CbcPkcs7, KeyBytes::Aes256(bytes)) => Self::Cbc256(Aes256::new(bytes.into())),
        }
    }

    /// 返回当前预展开引擎对应的 AES 模式。
    pub(super) const fn mode(&self) -> AesMode {
        match self {
            Self::Gcm128(_) | Self::Gcm192(_) | Self::Gcm256(_) => AesMode::Gcm,
            Self::Cbc128(_) | Self::Cbc192(_) | Self::Cbc256(_) => AesMode::CbcPkcs7,
        }
    }

    /// 返回当前预展开引擎对应的密钥位数。
    pub(super) const fn key_bits(&self) -> AesKeyBits {
        match self {
            Self::Gcm128(_) | Self::Cbc128(_) => AesKeyBits::Aes128,
            Self::Gcm192(_) | Self::Cbc192(_) => AesKeyBits::Aes192,
            Self::Gcm256(_) | Self::Cbc256(_) => AesKeyBits::Aes256,
        }
    }

    /// 在已预留好的主体缓冲区就地执行加密；GCM 写入尾部 16 字节标签（绑定 `aad`），CBC 写入 PKCS#7 填充。
    pub(super) fn encrypt_in_place(
        &self,
        body: &mut [u8],
        plaintext_len: usize,
        iv: &[u8],
        aad: &[u8],
    ) -> Result<(), CryptoError> {
        match self {
            Self::Gcm128(cipher) => {
                let nonce: &[u8; 12] = iv.try_into().expect("validated GCM nonce length is 12");
                gcm_encrypt_in_place(cipher, body, plaintext_len, nonce, aad)
            }
            Self::Gcm192(cipher) => {
                let nonce: &[u8; 12] = iv.try_into().expect("validated GCM nonce length is 12");
                gcm_encrypt_in_place(cipher, body, plaintext_len, nonce, aad)
            }
            Self::Gcm256(cipher) => {
                let nonce: &[u8; 12] = iv.try_into().expect("validated GCM nonce length is 12");
                gcm_encrypt_in_place(cipher, body, plaintext_len, nonce, aad)
            }
            Self::Cbc128(cipher) => {
                let iv: &[u8; 16] = iv.try_into().expect("validated CBC IV length is 16");
                cbc_encrypt_in_place(cipher, body, plaintext_len, iv)
            }
            Self::Cbc192(cipher) => {
                let iv: &[u8; 16] = iv.try_into().expect("validated CBC IV length is 16");
                cbc_encrypt_in_place(cipher, body, plaintext_len, iv)
            }
            Self::Cbc256(cipher) => {
                let iv: &[u8; 16] = iv.try_into().expect("validated CBC IV length is 16");
                cbc_encrypt_in_place(cipher, body, plaintext_len, iv)
            }
        }
    }

    /// 使用已校验长度的 IV/nonce 与密文主体执行解密（GCM 同时认证 `aad`），失败时擦除任何工作缓冲并统一返回
    /// [`CryptoError::Decrypt`]。
    pub(super) fn decrypt(
        &self,
        ciphertext: &[u8],
        iv: &[u8],
        aad: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        match self {
            Self::Gcm128(cipher) => {
                let nonce: &[u8; 12] = iv.try_into().expect("validated GCM nonce length is 12");
                gcm_decrypt(cipher, ciphertext, nonce, aad)
            }
            Self::Gcm192(cipher) => {
                let nonce: &[u8; 12] = iv.try_into().expect("validated GCM nonce length is 12");
                gcm_decrypt(cipher, ciphertext, nonce, aad)
            }
            Self::Gcm256(cipher) => {
                let nonce: &[u8; 12] = iv.try_into().expect("validated GCM nonce length is 12");
                gcm_decrypt(cipher, ciphertext, nonce, aad)
            }
            Self::Cbc128(cipher) => {
                let iv: &[u8; 16] = iv.try_into().expect("validated CBC IV length is 16");
                cbc_decrypt(cipher, ciphertext, iv)
            }
            Self::Cbc192(cipher) => {
                let iv: &[u8; 16] = iv.try_into().expect("validated CBC IV length is 16");
                cbc_decrypt(cipher, ciphertext, iv)
            }
            Self::Cbc256(cipher) => {
                let iv: &[u8; 16] = iv.try_into().expect("validated CBC IV length is 16");
                cbc_decrypt(cipher, ciphertext, iv)
            }
        }
    }
}

/// 复用预展开的 GCM 实例就地加密明文区域并写入尾部 16 字节认证标签。
fn gcm_encrypt_in_place<C>(
    cipher: &AesGcm<C, U12>,
    body: &mut [u8],
    plaintext_len: usize,
    nonce: &[u8; 12],
    aad: &[u8],
) -> Result<(), CryptoError>
where
    AesGcm<C, U12>: AeadInOut<NonceSize = U12, TagSize = U16>,
{
    let (message, tag_out) = body.split_at_mut(plaintext_len);
    let tag = cipher
        .encrypt_inout_detached(nonce.into(), aad, message.into())
        .map_err(|_| CryptoError::Encrypt)?;
    tag_out.copy_from_slice(&tag);
    Ok(())
}

/// 复用预展开的 GCM 实例校验尾部 16 字节标签与 `aad` 并解密，校验失败时擦除工作缓冲区。
fn gcm_decrypt<C>(
    cipher: &AesGcm<C, U12>,
    ciphertext: &[u8],
    nonce: &[u8; 12],
    aad: &[u8],
) -> Result<Vec<u8>, CryptoError>
where
    AesGcm<C, U12>: AeadInOut<NonceSize = U12, TagSize = U16>,
{
    let (body, tag) = ciphertext
        .split_last_chunk::<16>()
        .ok_or(CryptoError::Decrypt)?;
    let mut buf = Vec::new();
    buf.try_reserve_exact(body.len())
        .map_err(|_| CryptoError::OutputTooLarge {
            operation: "aes_gcm_decrypt",
        })?;
    buf.extend_from_slice(body);

    if cipher
        .decrypt_inout_detached(nonce.into(), aad, buf.as_mut_slice().into(), tag.into())
        .is_err()
    {
        buf.as_mut_slice().zeroize();
        return Err(CryptoError::Decrypt);
    }
    Ok(buf)
}

/// 复用预展开的 AES 块密码引用执行 CBC-PKCS7 就地加密，零重复轮密钥展开。
fn cbc_encrypt_in_place<C>(
    cipher: &C,
    body: &mut [u8],
    plaintext_len: usize,
    iv: &[u8; 16],
) -> Result<(), CryptoError>
where
    C: BlockCipherEncrypt,
    for<'a> cbc::Encryptor<&'a C>: InnerIvInit<Inner = &'a C, IvSize = U16> + BlockModeEncrypt,
{
    let enc = cbc::Encryptor::<&C>::inner_iv_init(cipher, iv.into());
    enc.encrypt_padded::<Pkcs7>(body, plaintext_len)
        .map(|_| ())
        .map_err(|_| CryptoError::Encrypt)
}

/// 复用预展开的 AES 块密码引用执行 CBC-PKCS7 解密并移除填充，失败时擦除部分明文缓冲。
fn cbc_decrypt<C>(cipher: &C, ciphertext: &[u8], iv: &[u8; 16]) -> Result<Vec<u8>, CryptoError>
where
    C: BlockCipherDecrypt,
    for<'a> cbc::Decryptor<&'a C>: InnerIvInit<Inner = &'a C, IvSize = U16> + BlockModeDecrypt,
{
    if !ciphertext.len().is_multiple_of(16) {
        return Err(CryptoError::Decrypt);
    }
    let mut out = Vec::new();
    out.try_reserve_exact(ciphertext.len())
        .map_err(|_| CryptoError::OutputTooLarge {
            operation: "aes_cbc_decrypt",
        })?;
    out.resize(ciphertext.len(), 0);

    let dec = cbc::Decryptor::<&C>::inner_iv_init(cipher, iv.into());
    match dec.decrypt_padded_b2b::<Pkcs7>(ciphertext, &mut out) {
        Ok(plaintext) => {
            let written = plaintext.len();
            out[written..].zeroize();
            out.truncate(written);
            Ok(out)
        }
        Err(_) => {
            out.as_mut_slice().zeroize();
            Err(CryptoError::Decrypt)
        }
    }
}
