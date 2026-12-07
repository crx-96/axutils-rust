//! AES-CBC + PKCS#7 加解密原语。

use ::aes::{Aes128, Aes192, Aes256};
use ::cbc::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use ::zeroize::Zeroize;

use crate::crypto::CryptoError;

use super::{AesKey, key::KeyBytes};

/// 在主体前 `plaintext_len` 字节上应用 PKCS#7，并将密文写回同一主体。
pub(super) fn encrypt_in_place(
    body: &mut [u8],
    plaintext_len: usize,
    key: &AesKey,
    iv: &[u8; 16],
) -> Result<(), CryptoError> {
    // 使用定长密钥与 IV 直接初始化后端，出错时由持有主体的容器层擦除。
    macro_rules! encrypt_with {
        ($cipher_ty:ty, $key_bytes:expr) => {{
            let enc = <$cipher_ty>::new($key_bytes.into(), iv.into());
            enc.encrypt_padded::<Pkcs7>(body, plaintext_len)
                .map(|_| ())
                .map_err(|_| CryptoError::Encrypt)
        }};
    }
    match key.key_bytes() {
        KeyBytes::Aes128(bytes) => encrypt_with!(::cbc::Encryptor<Aes128>, bytes),
        KeyBytes::Aes192(bytes) => encrypt_with!(::cbc::Encryptor<Aes192>, bytes),
        KeyBytes::Aes256(bytes) => encrypt_with!(::cbc::Encryptor<Aes256>, bytes),
    }
}

/// 检查块边界，解密并移除 PKCS#7 填充，失败时擦除部分明文。
pub(super) fn decrypt(
    ciphertext: &[u8],
    key: &AesKey,
    iv: &[u8; 16],
) -> Result<Vec<u8>, CryptoError> {
    if !ciphertext.len().is_multiple_of(16) {
        return Err(CryptoError::Decrypt);
    }
    let mut out = Vec::new();
    out.try_reserve_exact(ciphertext.len())
        .map_err(|_| CryptoError::OutputTooLarge {
            operation: "aes_cbc_decrypt",
        })?;
    out.resize(ciphertext.len(), 0);

    macro_rules! decrypt_with {
        ($cipher_ty:ty, $key_bytes:expr) => {{
            let dec = <$cipher_ty>::new($key_bytes.into(), iv.into());
            dec.decrypt_padded_b2b::<Pkcs7>(ciphertext, &mut out)
                .map(|s| s.len())
                .map_err(|_| CryptoError::Decrypt)
        }};
    }

    let result = match key.key_bytes() {
        KeyBytes::Aes128(bytes) => decrypt_with!(::cbc::Decryptor<Aes128>, bytes),
        KeyBytes::Aes192(bytes) => decrypt_with!(::cbc::Decryptor<Aes192>, bytes),
        KeyBytes::Aes256(bytes) => decrypt_with!(::cbc::Decryptor<Aes256>, bytes),
    };
    match result {
        Ok(written) => {
            out[written..].zeroize();
            out.truncate(written);
            Ok(out)
        }
        Err(error) => {
            out.as_mut_slice().zeroize();
            Err(error)
        }
    }
}
