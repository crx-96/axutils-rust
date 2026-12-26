//! 密钥输入预算、PEM 标签预检、后端错误映射与 DER 元数据解析辅助。
//!
//! 本模块仅提取算法匹配与最低安全强度所需的元数据（如 RSA 模数位宽、EC 命名曲线）；
//! 完整的密码学合法性仍由签验后端在最终签发/验签阶段校验。

use jsonwebtoken::errors::{Error, ErrorKind};

use crate::{algorithm::EcCurve, error::JwtError};

/// PEM/DER 密钥输入的最大允许字节数（128 KiB），防止后端解析前消耗过多资源。
pub(super) const MAX_KEY_BYTES: usize = 128 * 1024;
/// HMAC 共享密钥的最大允许字节数（4 KiB）；不同算法对应的最小长度由配置阶段校验。
pub(super) const MAX_HMAC_SECRET_BYTES: usize = 4096;

/// 从 PKCS#1 DER 顶层结构推断的 RSA 密钥角色外形，不代表完整密码学有效性。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RsaDerKind {
    /// 模数位宽与公开指数均满足最低安全约束的 PKCS#1 公钥外形。
    Public,
    /// 以合法版本整数（0 或 1）开头的 PKCS#1 私钥外形，剩余字段由后端校验。
    Private,
    /// 未识别、截断或不满足最低约束的 DER 字节流。
    Unknown,
}

/// 拒绝空密钥与超过 128 KiB 预算的输入，仅返回脱敏错误分类。
pub(super) fn validate_key_size(bytes: &[u8], kind: &'static str) -> Result<(), JwtError> {
    // 区分空密钥与超长输入，保持与历史错误分类一致。
    if bytes.is_empty() {
        return Err(JwtError::InvalidKey { kind });
    }
    if bytes.len() > MAX_KEY_BYTES {
        return Err(JwtError::InvalidConfig { field: "key_size" });
    }
    Ok(())
}

/// 在调用后端前校验 PEM 首段 BEGIN 标签与预期用途。
pub(super) fn validate_pem_label(
    bytes: &[u8],
    allowed: &[&str],
    kind: &'static str,
    signing: bool,
) -> Result<(), JwtError> {
    // 缺少 PEM 标签归类为不支持格式；公私钥角色不匹配归类为非法密钥。
    let Some(label) = pem_label(bytes) else {
        return Err(JwtError::UnsupportedKeyFormat { kind });
    };
    if allowed.contains(&label) {
        return Ok(());
    }
    if signing || label.contains("PRIVATE") || label.contains("PUBLIC") {
        Err(JwtError::InvalidKey { kind })
    } else {
        Err(JwtError::UnsupportedKeyFormat { kind })
    }
}

/// 将 `jsonwebtoken` 底层密钥解析错误映射为脱敏的固定分类，丢弃原始错误文本。
pub(super) fn map_backend_key_error(error: &Error, kind: &'static str) -> JwtError {
    match error.kind() {
        ErrorKind::InvalidEcdsaKey
        | ErrorKind::InvalidEddsaKey
        | ErrorKind::InvalidKeyFormat
        | ErrorKind::InvalidRsaKey(_) => JwtError::UnsupportedKeyFormat { kind },
        _ => JwtError::InvalidKey { kind },
    }
}

/// 计算 DER 编码正整数去除前导零后的有效位宽；全零或空切片返回 `None`。
fn der_positive_integer_bits(bytes: &[u8]) -> Option<usize> {
    let first_nonzero = bytes.iter().position(|byte| *byte != 0)?;
    let significant = &bytes[first_nonzero..];
    Some((significant.len() - 1) * 8 + (8 - significant[0].leading_zeros() as usize))
}

/// 读取 PKCS#1 RSA 公钥或私钥的有效模数位宽；结构截断或非正整数时返回 `None`。
pub(super) fn rsa_modulus_bits(bytes: &[u8]) -> Option<usize> {
    // 外层必须为单一完整 SEQUENCE；私钥先跳过版本整数，再读取模数。
    let (sequence, remainder) = read_der_value_and_rest(bytes, 0x30)?;
    if !remainder.is_empty() {
        return None;
    }
    let (first, rest) = read_der_value_and_rest(sequence, 0x02)?;
    let modulus = if first.len() == 1 && (first[0] == 0 || first[0] == 1) {
        read_der_value_and_rest(rest, 0x02)?.0
    } else {
        first
    };
    der_positive_integer_bits(modulus)
}

/// 单遍检查 PKCS#1 RSA DER 的模数位宽与公私钥外形，避免对同一 DER 重复解析。
pub(super) fn inspect_rsa_der(bytes: &[u8]) -> (Option<usize>, RsaDerKind) {
    // 仅解析顶层 SEQUENCE 及其前两个 INTEGER，防止越界读取或误扫描任意载荷。
    let Some((sequence, remainder)) = read_der_value_and_rest(bytes, 0x30) else {
        return (None, RsaDerKind::Unknown);
    };
    if !remainder.is_empty() {
        return (None, RsaDerKind::Unknown);
    }
    let Some((first, rest)) = read_der_value_and_rest(sequence, 0x02) else {
        return (None, RsaDerKind::Unknown);
    };
    if first.len() == 1 && (first[0] == 0 || first[0] == 1) {
        // 私钥版本标记后紧跟模数整数；缺少第二个整数视为未知外形。
        let Some((modulus, _)) = read_der_value_and_rest(rest, 0x02) else {
            return (None, RsaDerKind::Unknown);
        };
        return (der_positive_integer_bits(modulus), RsaDerKind::Private);
    }

    let modulus_bits = der_positive_integer_bits(first);
    let Some((second, remainder)) = read_der_value_and_rest(rest, 0x02) else {
        return (modulus_bits, RsaDerKind::Unknown);
    };
    // PKCS#1 公钥必须仅包含模数与公开指数，指数须为大于 2 的奇数且模数不小于 2048 位。
    let exponent = second
        .iter()
        .position(|byte| *byte != 0)
        .map(|index| &second[index..]);
    let exponent_is_usable = exponent.is_some_and(|exponent| {
        exponent.last().is_some_and(|byte| byte & 1 == 1) && (exponent.len() > 1 || exponent[0] > 2)
    }) && remainder.is_empty();
    let kind = if modulus_bits.is_some_and(|bits| bits >= 2048) && exponent_is_usable {
        RsaDerKind::Public
    } else {
        RsaDerKind::Unknown
    };
    (modulus_bits, kind)
}

/// 从 PKCS#8 `AlgorithmIdentifier` 读取受支持的 EC 命名曲线，忽略私钥标量中的偶然字节序列。
///
/// 仅解析 RFC 5208 + RFC 5480 定义的 PKCS#8 顶层结构，不接受 SEC1 顶层结构。
pub(super) fn ec_curve_from_private_der(bytes: &[u8]) -> Option<EcCurve> {
    /// `id-ecPublicKey`（1.2.840.10045.2.1）的 DER OID 值字节。
    const EC_PUBLIC_KEY_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
    /// `secp256r1`（1.2.840.10045.3.1.7）的 DER OID 值字节。
    const P256_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    /// `secp384r1`（1.3.132.0.34）的 DER OID 值字节。
    const P384_OID: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];

    // 严格按版本、AlgorithmIdentifier 与 privateKey 顺序解码；任意层级异常均返回 None。
    let (sequence, trailing) = read_der_value_and_rest(bytes, 0x30)?;
    if !trailing.is_empty() {
        return None;
    }
    let (version, rest) = read_der_value_and_rest(sequence, 0x02)?;
    if !matches!(version, [0] | [1]) {
        return None;
    }
    let (identifier, private_key) = read_der_value_and_rest(rest, 0x30)?;
    read_der_value_and_rest(private_key, 0x04)?;

    let (algorithm, parameters) = read_der_value_and_rest(identifier, 0x06)?;
    if algorithm != EC_PUBLIC_KEY_OID {
        return None;
    }
    let (curve, extra_parameters) = read_der_value_and_rest(parameters, 0x06)?;
    if !extra_parameters.is_empty() {
        return None;
    }
    if curve == P256_OID {
        Some(EcCurve::P256)
    } else if curve == P384_OID {
        Some(EcCurve::P384)
    } else {
        None
    }
}

/// 根据未压缩 SEC1 EC 公钥点字节长度识别所属曲线；坐标合法性由验签后端进一步验证。
pub(super) fn ec_curve_from_public_point(bytes: &[u8]) -> Option<EcCurve> {
    match (bytes.first(), bytes.len()) {
        (Some(0x04), 65) => Some(EcCurve::P256),
        (Some(0x04), 97) => Some(EcCurve::P384),
        _ => None,
    }
}

/// 提取 PEM 文本中首个 `-----BEGIN <LABEL>-----` 标签名，不解码 Base64 载荷。
fn pem_label(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    let start_marker = "-----BEGIN ";
    let start = text.find(start_marker)? + start_marker.len();
    let end = text[start..].find("-----")?;
    Some(&text[start..start + end])
}

/// 从 DER 字节前缀读取预期 tag 的载荷切片与剩余尾部；长度溢出、截断或 tag 不符返回 `None`。
fn read_der_value_and_rest(input: &[u8], expected_tag: u8) -> Option<(&[u8], &[u8])> {
    if input.len() < 2 || input[0] != expected_tag {
        return None;
    }
    let (length, header_size) = der_length(&input[1..])?;
    let end = header_size.checked_add(length)?.checked_add(1)?;
    if end > input.len() {
        return None;
    }
    Some((&input[1 + header_size..end], &input[end..]))
}

/// 解码 DER 定长长度字段，返回 `(载荷字节数, 长度字段字节数)`；拒绝不定长与越界编码。
fn der_length(input: &[u8]) -> Option<(usize, usize)> {
    let first = *input.first()?;
    if first & 0x80 == 0 {
        return Some((first as usize, 1));
    }
    let count = (first & 0x7f) as usize;
    if count == 0 || count > std::mem::size_of::<usize>() || input.len() < count + 1 {
        return None;
    }
    let mut length = 0usize;
    for byte in &input[1..=count] {
        length = length.checked_shl(8)?.checked_add(*byte as usize)?;
    }
    Some((length, count + 1))
}

#[cfg(test)]
mod tests {
    use super::{EcCurve, ec_curve_from_private_der};

    fn private_key_envelope() -> Vec<u8> {
        vec![
            0x30, 0x1c, 0x02, 0x01, 0x00, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d,
            0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x04, 0x02,
            0x00, 0x00,
        ]
    }

    #[test]
    fn only_named_curve_in_the_ec_algorithm_identifier_is_recognized() {
        let envelope = private_key_envelope();
        assert_eq!(ec_curve_from_private_der(&envelope), Some(EcCurve::P256));
        for (index, value) in [(0, 0x04), (4, 0x02), (5, 0x04), (15, 0x02), (26, 0x03)] {
            let mut malformed = envelope.clone();
            malformed[index] = value;
            assert_eq!(ec_curve_from_private_der(&malformed), None);
        }
        assert_eq!(ec_curve_from_private_der(&envelope[16..26]), None);
    }

    #[test]
    fn truncated_or_trailing_der_does_not_produce_curve_metadata() {
        let envelope = private_key_envelope();
        for length in 0..envelope.len() {
            assert_eq!(ec_curve_from_private_der(&envelope[..length]), None);
        }
        let mut trailing = envelope;
        trailing.push(0);
        assert_eq!(ec_curve_from_private_der(&trailing), None);
    }
}
