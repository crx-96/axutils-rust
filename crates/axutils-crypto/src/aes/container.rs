//! AES 容器格式、显式 IV/nonce 与单次精确分配的共享校验层。
//!
//! 严格保持与 3.x 二进制密文格式 100% 兼容：
//! - GCM 容器：`nonce (12B) || ciphertext || tag (16B)`（最小 28 字节）；
//! - CBC-PKCS7 容器：`iv (16B) || ciphertext (>=16B, 16 字节对齐)`（最小 32 字节）；
//! - 显式 IV/nonce 接口仅返回不含前置 IV/nonce 的密文主体。

use axutils_core::secret::{Zeroize, Zeroizing};

use crate::error::CryptoError;

use super::{AesMode, prepared::PreparedAes, random};

/// 使用系统随机 IV/nonce 加密，返回带前置 IV/nonce 的兼容容器。
pub(super) fn encrypt(prepared: &PreparedAes, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    encrypt_with_random_aad(prepared, plaintext, b"", random::fill_random)
}

/// 使用系统随机 nonce 与附加认证数据（AAD）加密，仅允许认证加密模式（GCM）。
pub(super) fn encrypt_with_aad(
    prepared: &PreparedAes,
    plaintext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if !prepared.mode().is_authenticated() {
        return Err(CryptoError::UnsupportedAad);
    }
    encrypt_with_random_aad(prepared, plaintext, aad, random::fill_random)
}

/// 校验容器最小长度，并使用其前置 IV/nonce 解密主体。
pub(super) fn decrypt(prepared: &PreparedAes, input: &[u8]) -> Result<Vec<u8>, CryptoError> {
    decrypt_inner(prepared, input, b"")
}

/// 校验容器最小长度与附加认证数据（AAD）并解密主体，仅允许认证加密模式（GCM）。
pub(super) fn decrypt_with_aad(
    prepared: &PreparedAes,
    input: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if !prepared.mode().is_authenticated() {
        return Err(CryptoError::UnsupportedAad);
    }
    decrypt_inner(prepared, input, aad)
}

/// 校验前置 IV/nonce 容器长度并按给定 `aad` 执行解密。
fn decrypt_inner(prepared: &PreparedAes, input: &[u8], aad: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let mode = prepared.mode();
    let iv_len = mode.iv_length();
    let minimum = iv_len + mode.min_body_length();
    if input.len() < minimum {
        return Err(CryptoError::CiphertextTooShort {
            minimum,
            length: input.len(),
        });
    }
    let (iv, body) = input.split_at(iv_len);
    prepared.decrypt(body, iv, aad)
}

/// 使用调用方提供的 IV/nonce 加密，仅返回不含 IV/nonce 的密文主体（GCM 含尾部标签）。
pub(super) fn encrypt_explicit_iv(
    prepared: &PreparedAes,
    plaintext: &[u8],
    iv: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    validate_iv(iv, prepared.mode())?;
    encrypt_body(prepared, plaintext, iv, b"", false)
}

/// 校验外置 IV/nonce 与主体最小长度后，执行对应模式的解密。
pub(super) fn decrypt_explicit_iv(
    prepared: &PreparedAes,
    ciphertext: &[u8],
    iv: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let mode = prepared.mode();
    validate_iv(iv, mode)?;
    let minimum = mode.min_body_length();
    if ciphertext.len() < minimum {
        return Err(CryptoError::CiphertextTooShort {
            minimum,
            length: ciphertext.len(),
        });
    }
    prepared.decrypt(ciphertext, iv, b"")
}

/// 从随机源就地填充栈上零化容器前缀，再单次分配最终缓冲区完成加密。
#[cfg(test)]
pub(super) fn encrypt_with_random<F>(
    prepared: &PreparedAes,
    plaintext: &[u8],
    source: F,
) -> Result<Vec<u8>, CryptoError>
where
    F: FnMut(&mut [u8]) -> Result<(), CryptoError>,
{
    encrypt_with_random_aad(prepared, plaintext, b"", source)
}

/// 从随机源填充前置 IV/nonce 并结合 `aad` 单次分配加密容器。
fn encrypt_with_random_aad<F>(
    prepared: &PreparedAes,
    plaintext: &[u8],
    aad: &[u8],
    mut source: F,
) -> Result<Vec<u8>, CryptoError>
where
    F: FnMut(&mut [u8]) -> Result<(), CryptoError>,
{
    let iv_len = prepared.mode().iv_length();
    let mut iv_buf = Zeroizing::new([0u8; 16]);
    let iv = &mut iv_buf[..iv_len];
    // 先调用随机源以保持错误优先级（RandomSource 优先于容量溢出），离开作用域时由 Zeroizing 自动清零。
    source(iv)?;
    encrypt_body(prepared, plaintext, iv, aad, true)
}

/// 单次预留最终输出缓冲区并就地加密；`include_prefix` 控制是否前置写入 `iv`。
fn encrypt_body(
    prepared: &PreparedAes,
    plaintext: &[u8],
    iv: &[u8],
    aad: &[u8],
    include_prefix: bool,
) -> Result<Vec<u8>, CryptoError> {
    let mode = prepared.mode();
    // 即使明文长度已是 16 的倍数，PKCS#7 仍必须附加整块 16 字节填充。
    let (overhead, operation) = match mode {
        AesMode::Gcm => (16, "aes_gcm_encrypt"),
        AesMode::CbcPkcs7 => (16 - (plaintext.len() % 16), "aes_cbc_encrypt"),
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

    // 一次性预留全部容量后再复制前缀与明文，避免扩容产生残留明文的旧堆块。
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
    if let Err(error) = prepared.encrypt_in_place(body, plaintext.len(), iv, aad) {
        // 加密失败时主体可能仍含明文或中间密文，释放前整段擦除。
        body.zeroize();
        return Err(error);
    }
    Ok(output)
}

/// 校验显式 IV/nonce 长度是否匹配当前模式，错误仅携带长度元数据。
fn validate_iv(iv: &[u8], mode: AesMode) -> Result<(), CryptoError> {
    if iv.len() != mode.iv_length() {
        return Err(CryptoError::InvalidIvLength {
            expected: mode.iv_length(),
            length: iv.len(),
        });
    }
    Ok(())
}
