//! 操作系统密码学安全随机生成（启用 `secure-random` feature 后可用）。
//!
//! 所有随机采样中间缓冲区均采用栈上 `Zeroizing<[u8; 64]>`，析构或失败返回时自动清零，
//! 避免在栈或临时堆缓冲中残留原始熵；容量溢出与系统随机源故障统一映射为脱敏的
//! [`CryptoError`]。

use axutils_core::secret::{SecretBytes, Zeroize, Zeroizing};

use crate::error::CryptoError;

/// 栈上批量采样缓冲区大小（字节）；固定 64 字节以控制栈占用并减少系统调用次数。
const STACK_BATCH_SIZE: usize = 64;

/// 小写十六进制 ASCII 映射表，供栈缓冲直写使用，避免每批产生额外堆分配。
const LOWER_HEX_TABLE: &[u8; 16] = b"0123456789abcdef";

/// 62 字符 ASCII 字母数字表（`0-9`、`A-Z`、`a-z`）；配合 `0..248`（`62 * 4`）拒绝采样无模偏。
const ALPHANUMERIC_TABLE: &[u8; 62] =
    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// 生成 `length` 字节的操作系统密码学安全随机数据。
///
/// 零长度直接返回空向量且不访问操作系统随机源；若随机源在写入过程中失败，已分配缓冲区会在
/// 返回错误前自动清零，不暴露部分随机结果。返回的缓冲区归调用方所有，调用方如存放密钥材料
/// 应自行管理清零生命周期。
///
/// # Errors
///
/// - `length` 无法预留精确缓冲区时返回 [`CryptoError::OutputTooLarge`]；
/// - 操作系统随机源不可用时返回 [`CryptoError::RandomSource`]。
///
/// # Examples
///
/// ```
/// use axutils_crypto::random::secure_random_bytes;
///
/// let bytes = secure_random_bytes(16).unwrap();
/// assert_eq!(bytes.len(), 16);
/// ```
pub fn secure_random_bytes(length: usize) -> Result<Vec<u8>, CryptoError> {
    bytes_with(length, fill_random)
}

/// 使用操作系统密码学安全随机源原地填充调用方切片，零堆分配。
///
/// 空切片直接返回 `Ok(())` 且不访问随机源；若随机源写入失败，目标切片在返回错误前自动清零，
/// 防止暴露部分随机字节。
///
/// # Errors
///
/// 操作系统随机源不可用时返回 [`CryptoError::RandomSource`]。
///
/// # Examples
///
/// ```
/// use axutils_crypto::random::secure_random_bytes_into;
///
/// let mut nonce = [0u8; 12];
/// secure_random_bytes_into(&mut nonce).unwrap();
/// ```
pub fn secure_random_bytes_into(dest: &mut [u8]) -> Result<(), CryptoError> {
    fill_into_with(dest, fill_random)
}

/// 生成 `length` 字节密码学安全随机材料并封装为析构自动清零且 `Debug` 脱敏的 [`SecretBytes`]。
///
/// 适合直接生成对称密钥、盐值或会话密钥；与 [`secure_random_bytes`] 相比免去调用方手动擦除负担。
///
/// # Errors
///
/// 容量预留失败返回 [`CryptoError::OutputTooLarge`]；随机源不可用返回 [`CryptoError::RandomSource`]。
pub fn secure_random_secret_bytes(length: usize) -> Result<SecretBytes, CryptoError> {
    Ok(SecretBytes::new(bytes_with(length, fill_random)?))
}

/// 生成 `length` 字符的密码学安全 ASCII 字母数字字符串（`0-9`、`A-Z`、`a-z`）。
///
/// 采用 `0..248`（`62 * 4`）拒绝采样彻底消除取模偏差，适用于 API Key、CSRF Token 与邀请码等
/// 安全令牌场景（弥补 `axutils-text::random` 非密码学采样的边界）。
///
/// # Errors
///
/// - `length` 无法预留精确缓冲区时返回 [`CryptoError::OutputTooLarge`]；
/// - 操作系统随机源不可用时返回 [`CryptoError::RandomSource`]。
///
/// # Examples
///
/// ```
/// use axutils_crypto::random::secure_random_alphanumeric;
///
/// let token = secure_random_alphanumeric(32).unwrap();
/// assert_eq!(token.len(), 32);
/// assert!(token.bytes().all(|b| b.is_ascii_alphanumeric()));
/// ```
pub fn secure_random_alphanumeric(length: usize) -> Result<String, CryptoError> {
    alphanumeric_with(length, fill_random)
}

/// 生成 `length` 位密码学安全 ASCII 数字字符串（`0`–`9`），保留前导零。
///
/// 采用 `0..250` 拒绝采样消除取模偏差；零长度不访问操作系统随机源；临时采样缓冲区使用
/// `Zeroizing<[u8; 64]>` 栈缓冲直写并在离开作用域时自动清零。
///
/// # Errors
///
/// - `length` 无法预留精确字符串缓冲区时返回 [`CryptoError::OutputTooLarge`]；
/// - 操作系统随机源不可用时返回 [`CryptoError::RandomSource`]。
///
/// # Examples
///
/// ```
/// use axutils_crypto::random::secure_random_digits;
///
/// let code = secure_random_digits(6).unwrap();
/// assert_eq!(code.len(), 6);
/// assert!(code.bytes().all(|b| b.is_ascii_digit()));
/// ```
pub fn secure_random_digits(length: usize) -> Result<String, CryptoError> {
    digits_with(length, fill_random)
}

/// 生成 `byte_length` 字节对应的小写十六进制安全随机字符串（输出长度为 `byte_length * 2`）。
///
/// 使用 `Zeroizing<[u8; 64]>` 栈缓冲分批读取随机字节并直写进预分配的结果字符串，零中间堆分配；
/// 零长度不访问操作系统随机源。
///
/// # Errors
///
/// - `byte_length * 2` 溢出、超过 `isize::MAX` 或无法预留容量时返回
///   [`CryptoError::OutputTooLarge`]；
/// - 操作系统随机源不可用时返回 [`CryptoError::RandomSource`]。
///
/// # Examples
///
/// ```
/// use axutils_crypto::random::secure_random_hex;
///
/// let token = secure_random_hex(16).unwrap();
/// assert_eq!(token.len(), 32);
/// assert!(token.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
/// ```
pub fn secure_random_hex(byte_length: usize) -> Result<String, CryptoError> {
    hex_with(byte_length, fill_random)
}

/// 调用操作系统随机源填充目标切片，屏蔽底层平台错误细节。
fn fill_random(output: &mut [u8]) -> Result<(), CryptoError> {
    getrandom::fill(output).map_err(|_| CryptoError::RandomSource)
}

/// 原地填充目标切片，空切片不触碰随机源；失败时清零已写区域。
fn fill_into_with<F>(dest: &mut [u8], mut fill: F) -> Result<(), CryptoError>
where
    F: FnMut(&mut [u8]) -> Result<(), CryptoError>,
{
    if dest.is_empty() {
        return Ok(());
    }
    if let Err(error) = fill(dest) {
        dest.zeroize();
        return Err(error);
    }
    Ok(())
}

/// 使用 `0..248`（`62 * 4`）均匀子集拒绝采样并直写 ASCII 字母数字字符串。
fn alphanumeric_with<F>(length: usize, mut fill: F) -> Result<String, CryptoError>
where
    F: FnMut(&mut [u8]) -> Result<(), CryptoError>,
{
    let mut output = Zeroizing::new(String::new());
    output
        .try_reserve_exact(length)
        .map_err(|_| CryptoError::OutputTooLarge {
            operation: "secure_random_alphanumeric",
        })?;
    if length == 0 {
        return Ok(String::new());
    }

    let mut batch = Zeroizing::new([0u8; STACK_BATCH_SIZE]);
    while output.len() < length {
        let count = (length - output.len()).min(STACK_BATCH_SIZE);
        let chunk = &mut batch[..count];
        fill(chunk)?;
        for &byte in chunk.iter() {
            if byte < 248 {
                output.push(ALPHANUMERIC_TABLE[(byte % 62) as usize] as char);
            }
        }
    }

    Ok(std::mem::take(&mut *output))
}

/// 使用 `Zeroizing<[u8; 64]>` 栈缓冲分批填充目标字节向量；私有注入点供单元测试验证失败路径。
fn bytes_with<F>(length: usize, mut fill: F) -> Result<Vec<u8>, CryptoError>
where
    F: FnMut(&mut [u8]) -> Result<(), CryptoError>,
{
    // 使用 Zeroizing 包裹输出缓冲：若填充中途失败或 unwind，已写入部分将自动清零。
    let mut output = Zeroizing::new(Vec::new());
    output
        .try_reserve_exact(length)
        .map_err(|_| CryptoError::OutputTooLarge {
            operation: "secure_random_bytes",
        })?;
    if length == 0 {
        return Ok(Vec::new());
    }

    let mut batch = Zeroizing::new([0u8; STACK_BATCH_SIZE]);
    let mut remaining = length;
    while remaining > 0 {
        let count = remaining.min(STACK_BATCH_SIZE);
        let chunk = &mut batch[..count];
        fill(chunk)?;
        output.extend_from_slice(chunk);
        remaining -= count;
    }

    Ok(std::mem::take(&mut *output))
}

/// 使用 `0..250` 均匀子集执行拒绝采样并直写数字字符串；拒绝 `250..=255` 消除模偏。
fn digits_with<F>(length: usize, mut fill: F) -> Result<String, CryptoError>
where
    F: FnMut(&mut [u8]) -> Result<(), CryptoError>,
{
    let mut output = Zeroizing::new(String::new());
    output
        .try_reserve_exact(length)
        .map_err(|_| CryptoError::OutputTooLarge {
            operation: "secure_random_digits",
        })?;
    if length == 0 {
        return Ok(String::new());
    }

    let mut batch = Zeroizing::new([0u8; STACK_BATCH_SIZE]);
    while output.len() < length {
        let count = (length - output.len()).min(STACK_BATCH_SIZE);
        let chunk = &mut batch[..count];
        fill(chunk)?;
        for &byte in chunk.iter() {
            if byte < 250 {
                output.push(char::from(b'0' + (byte % 10)));
            }
        }
    }

    Ok(std::mem::take(&mut *output))
}

/// 预检输出 Hex 长度后，通过 `Zeroizing<[u8; 64]>` 栈缓冲分批采样并直写小写十六进制字符。
fn hex_with<F>(byte_length: usize, mut fill: F) -> Result<String, CryptoError>
where
    F: FnMut(&mut [u8]) -> Result<(), CryptoError>,
{
    let hex_len = byte_length
        .checked_mul(2)
        .filter(|&length| length <= isize::MAX as usize)
        .ok_or(CryptoError::OutputTooLarge {
            operation: "secure_random_hex",
        })?;

    let mut output = Zeroizing::new(String::new());
    output
        .try_reserve_exact(hex_len)
        .map_err(|_| CryptoError::OutputTooLarge {
            operation: "secure_random_hex",
        })?;
    if byte_length == 0 {
        return Ok(String::new());
    }

    let mut batch = Zeroizing::new([0u8; STACK_BATCH_SIZE]);
    let mut remaining = byte_length;
    while remaining > 0 {
        let count = remaining.min(STACK_BATCH_SIZE);
        let chunk = &mut batch[..count];
        fill(chunk)?;
        for &byte in chunk.iter() {
            output.push(LOWER_HEX_TABLE[(byte >> 4) as usize] as char);
            output.push(LOWER_HEX_TABLE[(byte & 0x0F) as usize] as char);
        }
        remaining -= count;
    }

    Ok(std::mem::take(&mut *output))
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use axutils_codec::hex;

    use super::{bytes_with, digits_with, hex_with};
    use crate::error::CryptoError;

    #[test]
    fn zero_lengths_never_touch_source() {
        assert!(
            bytes_with(0, |_| panic!("source accessed"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(digits_with(0, |_| panic!("source accessed")).unwrap(), "");
        assert_eq!(hex_with(0, |_| panic!("source accessed")).unwrap(), "");
    }

    #[test]
    fn rejected_tail_is_resampled_and_leading_zero_is_preserved() {
        let mut values = [250, 251, 252, 253, 254, 255, 0, 9, 10, 249].into_iter();
        let mut calls = 0;
        let result = digits_with(4, |bytes| {
            calls += 1;
            for byte in bytes {
                *byte = values.next().expect("exactly the required samples");
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(result, "0909");
        assert_eq!(calls, 3);
        assert_eq!(values.next(), None);
    }

    #[test]
    fn accepted_byte_domain_has_equal_digit_counts() {
        let mut source = 0_u8..250;
        let digits = digits_with(250, |bytes| {
            for byte in bytes {
                *byte = source.next().unwrap();
            }
            Ok(())
        })
        .unwrap();
        for digit in b'0'..=b'9' {
            assert_eq!(digits.bytes().filter(|&value| value == digit).count(), 25);
        }
    }

    #[test]
    fn random_bytes_and_hex_preserve_exact_source_data_across_batches() {
        let fill_small = |bytes: &mut [u8]| {
            bytes.copy_from_slice(&[0, 15, 16, 255]);
            Ok(())
        };
        assert_eq!(bytes_with(4, fill_small).unwrap(), [0, 15, 16, 255]);
        assert_eq!(hex_with(4, fill_small).unwrap(), "000f10ff");

        let mut seq = 0u8;
        let multi_bytes = bytes_with(130, |chunk| {
            for b in chunk {
                *b = seq;
                seq = seq.wrapping_add(1);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(multi_bytes.len(), 130);
        assert_eq!(multi_bytes[0], 0);
        assert_eq!(multi_bytes[64], 64);
        assert_eq!(multi_bytes[129], 129);

        let mut seq_hex = 0u8;
        let multi_hex = hex_with(130, |chunk| {
            for b in chunk {
                *b = seq_hex;
                seq_hex = seq_hex.wrapping_add(1);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(multi_hex, hex::encode_lower(&multi_bytes).unwrap());
    }

    #[test]
    fn source_failures_return_only_error_even_after_partial_progress() {
        let fail = |bytes: &mut [u8]| {
            bytes.fill(7);
            Err(CryptoError::RandomSource)
        };
        assert_eq!(bytes_with(4, fail), Err(CryptoError::RandomSource));
        assert_eq!(hex_with(4, fail), Err(CryptoError::RandomSource));
        let mut calls = 0;
        assert_eq!(
            digits_with(2, |bytes| {
                calls += 1;
                if calls == 1 {
                    bytes.copy_from_slice(&[0, 255]);
                    Ok(())
                } else {
                    Err(CryptoError::RandomSource)
                }
            }),
            Err(CryptoError::RandomSource)
        );
        assert_eq!(calls, 2);

        let error = CryptoError::RandomSource;
        assert_eq!(
            error.to_string(),
            "operating system random source unavailable"
        );
        assert_eq!(format!("{error:?}"), "RandomSource");
        assert!(error.source().is_none());
    }

    #[test]
    fn impossible_capacity_and_hex_overflow_fail_before_sampling() {
        for length in [usize::MAX, isize::MAX as usize + 1] {
            assert!(matches!(
                bytes_with(length, |_| panic!("source accessed")),
                Err(CryptoError::OutputTooLarge { .. })
            ));
            assert!(matches!(
                digits_with(length, |_| panic!("source accessed")),
                Err(CryptoError::OutputTooLarge { .. })
            ));
        }
        for length in [usize::MAX, usize::MAX / 2 + 1, isize::MAX as usize / 2 + 1] {
            assert_eq!(
                hex_with(length, |_| panic!("source accessed")),
                Err(CryptoError::OutputTooLarge {
                    operation: "secure_random_hex"
                })
            );
        }
    }
}
