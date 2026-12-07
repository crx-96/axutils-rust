//! AES 容器格式、显式 IV/nonce 与共享校验。

use ::zeroize::Zeroize;

use crate::crypto::CryptoError;

use super::{AesKey, AesMode, cbc, gcm, random};

/// 使用系统随机 IV/nonce 加密，返回带前缀的容器。
pub(crate) fn encrypt(
    plaintext: &[u8],
    key: &AesKey,
    mode: AesMode,
) -> Result<Vec<u8>, CryptoError> {
    encrypt_with_random(plaintext, key, mode, random::fill_random)
}

/// 校验容器最小长度，并使用其前缀解密主体。
pub(crate) fn decrypt(input: &[u8], key: &AesKey, mode: AesMode) -> Result<Vec<u8>, CryptoError> {
    let iv_len = mode.iv_length();
    let minimum = iv_len + mode.min_body_length();
    if input.len() < minimum {
        return Err(CryptoError::CiphertextTooShort {
            minimum,
            length: input.len(),
        });
    }
    let (iv, body) = input.split_at(iv_len);
    decrypt_validated(body, key, iv, mode)
}

/// 用调用方提供的 IV/nonce 加密，仅返回密文主体（GCM 包含标签）。
pub(crate) fn encrypt_explicit_iv(
    plaintext: &[u8],
    key: &AesKey,
    iv: &[u8],
    mode: AesMode,
) -> Result<Vec<u8>, CryptoError> {
    validate_iv(iv, mode)?;
    encrypt_body(plaintext, key, mode, iv, false)
}

/// 从随机源就地填充栈上容器前缀，再单次分配输出缓冲区完成加密。
pub(super) fn encrypt_with_random<F>(
    plaintext: &[u8],
    key: &AesKey,
    mode: AesMode,
    mut source: F,
) -> Result<Vec<u8>, CryptoError>
where
    F: FnMut(&mut [u8]) -> Result<(), CryptoError>,
{
    let iv_len = mode.iv_length();
    let mut iv_buf = [0u8; 16];
    let iv = &mut iv_buf[..iv_len];
    // 先调用随机源保持错误优先级（RandomSource 优先于容量错误），失败时立即清零栈缓冲。
    if let Err(error) = source(iv) {
        iv_buf.zeroize();
        return Err(error);
    }
    let result = encrypt_body(plaintext, key, mode, iv, true);
    iv_buf.zeroize();
    result
}

/// 单次预留最终缓冲区并就地生成密文主体；`include_prefix` 控制是否将 `iv` 写入输出前缀。
fn encrypt_body(
    plaintext: &[u8],
    key: &AesKey,
    mode: AesMode,
    iv: &[u8],
    include_prefix: bool,
) -> Result<Vec<u8>, CryptoError> {
    // 即使明文已对齐，PKCS#7 也要写入整个填充块。
    let (overhead, operation) = match mode {
        AesMode::Gcm => (16, "aes_gcm_encrypt"),
        AesMode::CbcPkcs7 => (16 - plaintext.len() % 16, "aes_cbc_encrypt"),
    };
    let body_len = plaintext
        .len()
        .checked_add(overhead)
        .ok_or(CryptoError::OutputTooLarge { operation })?;
    let prefix_len = if include_prefix { iv.len() } else { 0 };
    let operation = if include_prefix {
        "aes_encrypt"
    } else {
        operation
    };
    let total = prefix_len
        .checked_add(body_len)
        .ok_or(CryptoError::OutputTooLarge { operation })?;

    // 一次性获取全部容量后再复制前缀与明文，避免扩容产生旧明文堆副本。
    let mut output = Vec::new();
    output
        .try_reserve_exact(total)
        .map_err(|_| CryptoError::OutputTooLarge { operation })?;
    if include_prefix {
        output.extend_from_slice(iv);
    }
    output.extend_from_slice(plaintext);
    output.resize(total, 0);
    let body = &mut output[prefix_len..];
    let result = match mode {
        AesMode::Gcm => {
            let nonce: &[u8; 12] = iv.try_into().expect("validated GCM nonce length is 12");
            gcm::encrypt_in_place(body, plaintext.len(), key, nonce)
        }
        AesMode::CbcPkcs7 => {
            let iv: &[u8; 16] = iv.try_into().expect("validated CBC IV length is 16");
            cbc::encrypt_in_place(body, plaintext.len(), key, iv)
        }
    };
    // 后端失败时主体可能仍含明文或部分加密结果，释放前擦除整段。
    if let Err(error) = result {
        body.zeroize();
        return Err(error);
    }
    Ok(output)
}

/// 校验外置 IV/nonce 和主体最小长度后，执行对应模式的解密。
pub(crate) fn decrypt_explicit_iv(
    ciphertext: &[u8],
    key: &AesKey,
    iv: &[u8],
    mode: AesMode,
) -> Result<Vec<u8>, CryptoError> {
    validate_iv(iv, mode)?;
    let minimum = mode.min_body_length();
    if ciphertext.len() < minimum {
        return Err(CryptoError::CiphertextTooShort {
            minimum,
            length: ciphertext.len(),
        });
    }
    decrypt_validated(ciphertext, key, iv, mode)
}

/// 在调用方已验证 IV 长度与主体最小长度后按模式分派解密。
fn decrypt_validated(
    ciphertext: &[u8],
    key: &AesKey,
    iv: &[u8],
    mode: AesMode,
) -> Result<Vec<u8>, CryptoError> {
    match mode {
        AesMode::Gcm => {
            let nonce: &[u8; 12] = iv.try_into().expect("validated GCM nonce length is 12");
            gcm::decrypt(ciphertext, key, nonce)
        }
        AesMode::CbcPkcs7 => {
            let iv: &[u8; 16] = iv.try_into().expect("validated CBC IV length is 16");
            cbc::decrypt(ciphertext, key, iv)
        }
    }
}

/// 拒绝当前模式不支持的 IV 长度，错误只携带长度。
fn validate_iv(iv: &[u8], mode: AesMode) -> Result<(), CryptoError> {
    if iv.len() != mode.iv_length() {
        return Err(CryptoError::InvalidIvLength {
            expected: mode.iv_length(),
            length: iv.len(),
        });
    }
    Ok(())
}
