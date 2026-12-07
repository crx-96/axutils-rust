//! AES-GCM 加解密原语。

use ::aes::{Aes128, Aes192, Aes256};
use ::aes_gcm::aead::consts::U12;
use ::aes_gcm::{AeadInOut, AesGcm, KeyInit};
use ::zeroize::Zeroize;

use crate::crypto::CryptoError;

use super::{AesKey, key::KeyBytes};

/// 在主体的明文区域就地加密，将 16 字节认证标签写到预留的尾部。
pub(super) fn encrypt_in_place(
    body: &mut [u8],
    plaintext_len: usize,
    key: &AesKey,
    nonce: &[u8; 12],
) -> Result<(), CryptoError> {
    let (message, tag_out) = body.split_at_mut(plaintext_len);

    // 使用定长密钥与 nonce 引用直接构造后端，沿用空 AAD，免去重复长度校验与栈拷贝。
    macro_rules! encrypt_with {
        ($cipher_ty:ty, $key_bytes:expr) => {{
            let cipher = <$cipher_ty>::new($key_bytes.into());
            cipher
                .encrypt_inout_detached(nonce.into(), b"", message.into())
                .map_err(|_| CryptoError::Encrypt)?
        }};
    }
    let tag = match key.key_bytes() {
        KeyBytes::Aes128(bytes) => encrypt_with!(AesGcm<Aes128, U12>, bytes),
        KeyBytes::Aes192(bytes) => encrypt_with!(AesGcm<Aes192, U12>, bytes),
        KeyBytes::Aes256(bytes) => encrypt_with!(AesGcm<Aes256, U12>, bytes),
    };
    // 只有加密成功才写入标签，失败时由容器层清零主体。
    tag_out.copy_from_slice(&tag);
    Ok(())
}

/// 校验主体尾部的认证标签，成功后返回明文，失败时擦除工作缓冲区。
pub(super) fn decrypt(
    ciphertext: &[u8],
    key: &AesKey,
    nonce: &[u8; 12],
) -> Result<Vec<u8>, CryptoError> {
    let (body, tag) = ciphertext
        .split_last_chunk::<16>()
        .ok_or(CryptoError::Decrypt)?;
    let mut buf = Vec::new();
    buf.try_reserve_exact(body.len())
        .map_err(|_| CryptoError::OutputTooLarge {
            operation: "aes_gcm_decrypt",
        })?;
    buf.extend_from_slice(body);

    // 直接借用定长密钥、nonce 与 tag 引用初始化后端，不产生额外的栈上明文密钥副本。
    macro_rules! decrypt_with {
        ($cipher_ty:ty, $key_bytes:expr) => {{
            let cipher = <$cipher_ty>::new($key_bytes.into());
            cipher.decrypt_inout_detached(nonce.into(), b"", buf.as_mut_slice().into(), tag.into())
        }};
    }

    let result = match key.key_bytes() {
        KeyBytes::Aes128(bytes) => decrypt_with!(AesGcm<Aes128, U12>, bytes),
        KeyBytes::Aes192(bytes) => decrypt_with!(AesGcm<Aes192, U12>, bytes),
        KeyBytes::Aes256(bytes) => decrypt_with!(AesGcm<Aes256, U12>, bytes),
    };
    if result.is_err() {
        buf.as_mut_slice().zeroize();
        return Err(CryptoError::Decrypt);
    }
    Ok(buf)
}
