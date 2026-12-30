//! 十六进制编解码；零第三方依赖，默认始终可用。
//!
//! 编码路径使用预分配精确容量与编译期静态 ASCII 字节查表；解码路径使用编译期 256 字节查找表
//! 单遍校验并解码，优先检查输入长度奇偶性，拒绝空白、`0x` 前缀及任何非法字符。

use crate::error::CodecError;

/// 小写十六进制 ASCII 映射表。
const LOWER_TABLE: &[u8; 16] = b"0123456789abcdef";

/// 大写十六进制 ASCII 映射表。
const UPPER_TABLE: &[u8; 16] = b"0123456789ABCDEF";

/// 编译期解码查找表中表示非法十六进制字符的哨兵值。
const INVALID_NIBBLE: u8 = 0xFF;

/// 编译期生成的 256 字节单遍十六进制解码查找表；非法字节映射为 [`INVALID_NIBBLE`]。
const HEX_DECODE_LUT: [u8; 256] = build_decode_lut();

/// 在编译期填充 256 项十六进制解码查找表，同时接受 `0-9`、`a-f` 与 `A-F`。
const fn build_decode_lut() -> [u8; 256] {
    let mut lut = [INVALID_NIBBLE; 256];
    let mut byte = b'0';
    while byte <= b'9' {
        lut[byte as usize] = byte - b'0';
        byte += 1;
    }
    let mut byte = b'a';
    while byte <= b'f' {
        lut[byte as usize] = byte - b'a' + 10;
        byte += 1;
    }
    let mut byte = b'A';
    while byte <= b'F' {
        lut[byte as usize] = byte - b'A' + 10;
        byte += 1;
    }
    lut
}

/// 按给定静态查表将输入字节编码到已精确预分配的 `String`。
///
/// 查表元素均为 `< 128` 的 ASCII 字节，直接通过 `push(byte as char)` 写入可保持 100% 安全代码
/// 且免除 `Vec<u8> -> String` 的二次 UTF-8 校验扫描。
fn encode_with_table(input: &[u8], table: &[u8; 16]) -> Result<String, CodecError> {
    let len = input
        .len()
        .checked_mul(2)
        .ok_or(CodecError::OutputTooLarge {
            operation: "hex_encode",
        })?;
    let mut out = String::new();
    out.try_reserve_exact(len)
        .map_err(|_| CodecError::OutputTooLarge {
            operation: "hex_encode",
        })?;
    for &byte in input {
        out.push(table[(byte >> 4) as usize] as char);
        out.push(table[(byte & 0x0F) as usize] as char);
    }
    Ok(out)
}

/// 将字节序列编码为小写十六进制字符串。
///
/// # Errors
///
/// 输出长度计算溢出或无法预留精确缓冲区时返回 [`CodecError::OutputTooLarge`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::hex;
///
/// assert_eq!(hex::encode_lower([0x00, 0xAF]).unwrap(), "00af");
/// ```
pub fn encode_lower(input: impl AsRef<[u8]>) -> Result<String, CodecError> {
    encode_with_table(input.as_ref(), LOWER_TABLE)
}

/// 将字节序列编码为大写十六进制字符串。
///
/// # Errors
///
/// 输出长度计算溢出或无法预留精确缓冲区时返回 [`CodecError::OutputTooLarge`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::hex;
///
/// assert_eq!(hex::encode_upper([0x00, 0xaf]).unwrap(), "00AF");
/// ```
pub fn encode_upper(input: impl AsRef<[u8]>) -> Result<String, CodecError> {
    encode_with_table(input.as_ref(), UPPER_TABLE)
}

/// 将定长字节数组直接编码为小写十六进制字符串，适用于 MD5 等固定尺寸摘要输出。
///
/// 编译期断言数组长度翻倍不溢出 `isize::MAX`，内部单次按精确长度 `N * 2` 预分配。
///
/// # Examples
///
/// ```
/// use axutils_codec::hex;
///
/// assert_eq!(hex::encode_lower_fixed(&[0xde, 0xad, 0xbe, 0xef]), "deadbeef");
/// ```
#[must_use]
pub fn encode_lower_fixed<const N: usize>(input: &[u8; N]) -> String {
    const {
        assert!(
            N <= (isize::MAX as usize) / 2,
            "fixed hex input length overflows allocation limit"
        );
    }
    let mut out = String::with_capacity(N * 2);
    for &byte in input {
        out.push(LOWER_TABLE[(byte >> 4) as usize] as char);
        out.push(LOWER_TABLE[(byte & 0x0F) as usize] as char);
    }
    out
}

/// 将十六进制字符串单遍解码为字节向量。
///
/// 同时接受大小写 ASCII 十六进制字符，严格拒绝奇数长度、空白字符、`0x` 前缀及非十六进制字符。
/// 当长度既为奇数又含非法字符时，优先报告 [`CodecError::OddHexLength`]。
///
/// # Errors
///
/// - 输入长度为奇数时返回 [`CodecError::OddHexLength`]；
/// - 含非法字符时返回 [`CodecError::InvalidHex`]，携带首个非法字符字节偏移；
/// - 无法预留精确输出缓冲区时返回 [`CodecError::OutputTooLarge`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::hex;
///
/// assert_eq!(hex::decode("00Ff").unwrap(), vec![0x00, 0xFF]);
/// assert!(hex::decode("0x0f").is_err());
/// ```
pub fn decode(input: &str) -> Result<Vec<u8>, CodecError> {
    let bytes = input.as_bytes();
    // 优先执行奇偶性校验，确保奇数长度错误语义稳定。
    if !bytes.len().is_multiple_of(2) {
        return Err(CodecError::OddHexLength {
            length: bytes.len(),
        });
    }

    let mut out = Vec::new();
    out.try_reserve_exact(bytes.len() / 2)
        .map_err(|_| CodecError::OutputTooLarge {
            operation: "hex_decode",
        })?;

    // 按双字节切片单遍查表解码；高位或低位任一为 0xFF 时高半字节非零。
    for (pair_index, chunk) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = HEX_DECODE_LUT[chunk[0] as usize];
        let lo = HEX_DECODE_LUT[chunk[1] as usize];
        if (hi | lo) & 0xF0 != 0 {
            let position = if hi == INVALID_NIBBLE {
                pair_index * 2
            } else {
                pair_index * 2 + 1
            };
            return Err(CodecError::InvalidHex { position });
        }
        out.push((hi << 4) | lo);
    }

    Ok(out)
}

/// 将定长十六进制字符串零堆分配解码为固定长度字节数组 `[u8; N]`。
///
/// 适用于 16/32 字节摘要、密钥或固定长度令牌的栈上解码；长度不等于 `N * 2` 时直接返回
/// [`CodecError::InvalidHexLength`]，包含非法字符时返回 [`CodecError::InvalidHex`]。
///
/// # Errors
///
/// - 输入长度不等于 `N * 2` 时返回 [`CodecError::InvalidHexLength`]；
/// - 包含非 `0-9a-fA-F` 字符时返回 [`CodecError::InvalidHex`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::hex;
///
/// let bytes: [u8; 4] = hex::decode_fixed("deadBEEF").unwrap();
/// assert_eq!(bytes, [0xde, 0xad, 0xbe, 0xef]);
/// assert!(hex::decode_fixed::<4>("dead").is_err());
/// ```
pub fn decode_fixed<const N: usize>(input: &str) -> Result<[u8; N], CodecError> {
    const {
        assert!(
            N <= (isize::MAX as usize) / 2,
            "fixed hex output length overflows allocation limit"
        );
    }
    let bytes = input.as_bytes();
    let expected = N * 2;
    if bytes.len() != expected {
        return Err(CodecError::InvalidHexLength {
            expected,
            actual: bytes.len(),
        });
    }

    let mut out = [0u8; N];
    for (pair_index, (chunk, slot)) in bytes.as_chunks::<2>().0.iter().zip(&mut out).enumerate() {
        let hi = HEX_DECODE_LUT[chunk[0] as usize];
        let lo = HEX_DECODE_LUT[chunk[1] as usize];
        if (hi | lo) & 0xF0 != 0 {
            let position = if hi == INVALID_NIBBLE {
                pair_index * 2
            } else {
                pair_index * 2 + 1
            };
            return Err(CodecError::InvalidHex { position });
        }
        *slot = (hi << 4) | lo;
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{HEX_DECODE_LUT, INVALID_NIBBLE, build_decode_lut};

    #[test]
    fn decode_lut_matches_ascii_hex_digits() {
        let lut = build_decode_lut();
        assert_eq!(lut, HEX_DECODE_LUT);
        for byte in 0u8..=255 {
            let expected = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => INVALID_NIBBLE,
            };
            assert_eq!(lut[byte as usize], expected);
        }
    }
}
