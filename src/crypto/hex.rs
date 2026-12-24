//! 十六进制编解码；不依赖任何第三方 crate，默认可用。

use crate::crypto::CryptoError;

/// 小写十六进制字符表。
const LOWER: &[u8; 16] = b"0123456789abcdef";
/// 大写十六进制字符表。
const UPPER: &[u8; 16] = b"0123456789ABCDEF";
/// 非法十六进制字节在解码查找表中的哨兵值。
const INVALID_NIBBLE: u8 = 0xFF;

/// 编译期生成的 256 字节单遍十六进制解码查找表；非法字符映射为 `INVALID_NIBBLE`。
const HEX_DECODE_LUT: [u8; 256] = build_decode_lut();

/// 在编译期构造 256 项十六进制解码 LUT，支持大小写 ASCII 十六进制字符。
const fn build_decode_lut() -> [u8; 256] {
    let mut lut = [INVALID_NIBBLE; 256];
    let mut b = b'0';
    while b <= b'9' {
        lut[b as usize] = b - b'0';
        b += 1;
    }
    let mut b = b'a';
    while b <= b'f' {
        lut[b as usize] = b - b'a' + 10;
        b += 1;
    }
    let mut b = b'A';
    while b <= b'F' {
        lut[b as usize] = b - b'A' + 10;
        b += 1;
    }
    lut
}

/// 使用给定 ASCII 映射表将原始字节直接编码到 `String`，避免二次 UTF-8 验证扫描。
fn encode(input: &[u8], table: &[u8; 16]) -> Result<String, CryptoError> {
    let len = input
        .len()
        .checked_mul(2)
        .ok_or(CryptoError::OutputTooLarge {
            operation: "hex_encode",
        })?;
    let mut out = String::new();
    out.try_reserve_exact(len)
        .map_err(|_| CryptoError::OutputTooLarge {
            operation: "hex_encode",
        })?;
    for &byte in input {
        out.push(table[(byte >> 4) as usize] as char);
        out.push(table[(byte & 0x0f) as usize] as char);
    }
    Ok(out)
}

/// 将字节切片编码为小写十六进制字符串。
pub(crate) fn encode_lower(input: &[u8]) -> Result<String, CryptoError> {
    encode(input, LOWER)
}

/// 将字节切片编码为大写十六进制字符串。
pub(crate) fn encode_upper(input: &[u8]) -> Result<String, CryptoError> {
    encode(input, UPPER)
}

/// 将固定 16 字节摘要编码为 32 字符小写十六进制字符串。
#[cfg(feature = "md5")]
pub(crate) fn encode_lower_fixed(input: &[u8; 16]) -> String {
    let mut out = String::with_capacity(32);
    for &byte in input {
        out.push(LOWER[(byte >> 4) as usize] as char);
        out.push(LOWER[(byte & 0x0f) as usize] as char);
    }
    out
}

/// 单遍使用 256B 查找表校验并解码十六进制字符串，保持奇偶校验优先与首个非法位置语义。
pub(crate) fn decode(input: &str) -> Result<Vec<u8>, CryptoError> {
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err(CryptoError::OddHexLength {
            length: bytes.len(),
        });
    }
    let mut out = Vec::new();
    out.try_reserve_exact(bytes.len() / 2)
        .map_err(|_| CryptoError::OutputTooLarge {
            operation: "hex_decode",
        })?;
    for (pair_index, chunk) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = HEX_DECODE_LUT[chunk[0] as usize];
        let lo = HEX_DECODE_LUT[chunk[1] as usize];
        if (hi | lo) & 0xF0 != 0 {
            let position = if hi == INVALID_NIBBLE {
                pair_index * 2
            } else {
                pair_index * 2 + 1
            };
            return Err(CryptoError::InvalidHex { position });
        }
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super as hex_codec;
    use crate::crypto::CryptoError;

    #[test]
    fn encode_lower_and_upper() {
        assert_eq!(hex_codec::encode_lower(&[]).unwrap(), "");
        assert_eq!(hex_codec::encode_lower(&[0x00, 0xff]).unwrap(), "00ff");
        assert_eq!(hex_codec::encode_upper(&[0x00, 0xff]).unwrap(), "00FF");
    }

    #[test]
    fn decode_accepts_mixed_case() {
        assert_eq!(hex_codec::decode("00Ff").unwrap(), vec![0x00, 0xff]);
        assert_eq!(hex_codec::decode("").unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn decode_rejects_odd_length() {
        assert_eq!(
            hex_codec::decode("abc").unwrap_err(),
            CryptoError::OddHexLength { length: 3 }
        );
    }

    #[test]
    fn decode_rejects_invalid_char() {
        assert_eq!(
            hex_codec::decode("zz").unwrap_err(),
            CryptoError::InvalidHex { position: 0 }
        );
        assert_eq!(
            hex_codec::decode("0g").unwrap_err(),
            CryptoError::InvalidHex { position: 1 }
        );
        assert_eq!(
            hex_codec::decode("00ff!0").unwrap_err(),
            CryptoError::InvalidHex { position: 4 }
        );
    }

    #[test]
    fn decode_rejects_whitespace_and_0x_prefix() {
        assert!(hex_codec::decode("0x0f").is_err());
        assert!(hex_codec::decode("0f 0f").is_err());
        assert!(hex_codec::decode(" 0f").is_err());
    }

    #[test]
    fn roundtrip_all_bytes() {
        let input: Vec<u8> = (0u8..=255).collect();
        let encoded = hex_codec::encode_lower(&input).unwrap();
        assert_eq!(hex_codec::decode(&encoded).unwrap(), input);
    }
}
