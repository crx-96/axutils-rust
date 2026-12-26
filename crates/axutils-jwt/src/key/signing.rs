//! 拥有型 JWT 签名密钥封装，支持 HMAC 与 RSA/EC/Ed25519 私钥 PEM/DER 输入。

use std::fmt;

use jsonwebtoken::EncodingKey;

use super::shared::{
    MAX_HMAC_SECRET_BYTES, RsaDerKind, ec_curve_from_private_der, inspect_rsa_der,
    map_backend_key_error, rsa_modulus_bits, validate_key_size, validate_pem_label,
};
use crate::{
    algorithm::{EcCurve, KeyFamily},
    error::JwtError,
};

/// 拥有型 JWT 签名密钥。
///
/// 该类型不实现 `Clone` 且不提供读取原始密钥字节的公共 API；`Display` 与 `Debug`
/// 仅输出密钥族分类，绝不泄露密钥原文。HMAC 接受原始共享密钥字节；非对称算法仅接受对应
/// 算法族的私钥格式。不透明 DER 字节的部分密码学结构检查延迟到签发阶段执行。
///
/// # Examples
///
/// ```
/// use axutils_jwt::{JwtError, JwtSigningKey};
///
/// let key = JwtSigningKey::from_hmac_secret([0x11; 32])?;
/// assert_eq!(format!("{key}"), "JwtSigningKey(Hmac)");
/// # Ok::<(), JwtError>(())
/// ```
pub struct JwtSigningKey {
    /// 密钥所属的算法族。
    family: KeyFamily,
    /// 底层 `jsonwebtoken` 编码密钥。
    backend: EncodingKey,
    /// 已解析出的 RSA 模数位宽（仅 RSA 密钥适用）。
    rsa_modulus_bits: Option<usize>,
    /// 已解析出的 EC 命名曲线（仅 EC 密钥适用）。
    ec_curve: Option<EcCurve>,
    /// 从 PKCS#1 RSA DER 识别出的公私钥外形（用于拦截将公钥 DER 误传为签名密钥）。
    rsa_der_kind: RsaDerKind,
}

impl fmt::Debug for JwtSigningKey {
    /// 仅展示密钥族并将密钥内容脱敏为 `"[redacted]"`。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JwtSigningKey")
            .field("family", &self.family)
            .field("key", &"[redacted]")
            .finish()
    }
}

impl fmt::Display for JwtSigningKey {
    /// 仅输出脱敏后的密钥族名称。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "JwtSigningKey({:?})", self.family)
    }
}

impl JwtSigningKey {
    /// 从原始 HMAC 共享密钥字节构造签名密钥。
    ///
    /// 密钥不能为空且最多 4096 字节；不同 HS 算法要求的最小字节长度（HS256=32、HS384=48、
    /// HS512=64）在 [`crate::JwtConfig::new`] 或 [`crate::JwtCodec`] 构造阶段检查。
    ///
    /// # Errors
    ///
    /// 密钥为空或超过 4096 字节时返回 [`JwtError::InvalidKey`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_jwt::{JwtError, JwtSigningKey};
    ///
    /// let key = JwtSigningKey::from_hmac_secret([0x11; 32])?;
    /// let _ = format!("{key:?}");
    /// # Ok::<(), JwtError>(())
    /// ```
    pub fn from_hmac_secret(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        if bytes.is_empty() || bytes.len() > MAX_HMAC_SECRET_BYTES {
            return Err(JwtError::InvalidKey {
                kind: "hmac_secret",
            });
        }
        let backend = EncodingKey::from_secret(bytes)
            .map_err(|error| map_backend_key_error(&error, "hmac_secret"))?;
        Ok(Self {
            family: KeyFamily::Hmac,
            backend,
            rsa_modulus_bits: None,
            ec_curve: None,
            rsa_der_kind: RsaDerKind::Unknown,
        })
    }

    /// 从 RSA PKCS#1 或 PKCS#8 私钥 PEM 构造签名密钥。
    ///
    /// 仅接受 `RSA PRIVATE KEY` 或包含 RSA 私钥的 `PRIVATE KEY` 标签；公钥标签、证书、
    /// EC 私钥与 Ed25519 私钥均会被拒绝。PEM 输入上限为 128 KiB。
    ///
    /// # Errors
    ///
    /// 输入为空或标签角色不符返回 [`JwtError::InvalidKey`]；输入超过 128 KiB 返回
    /// [`JwtError::InvalidConfig`]；PEM 格式非法或无法解析返回
    /// [`JwtError::UnsupportedKeyFormat`]。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils_jwt::JwtSigningKey;
    ///
    /// let pem = std::fs::read("rsa-private.pem")?;
    /// let _key = JwtSigningKey::from_rsa_pem(pem)?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn from_rsa_pem(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        validate_key_size(bytes, "rsa_pem")?;
        validate_pem_label(bytes, &["RSA PRIVATE KEY", "PRIVATE KEY"], "rsa_pem", true)?;
        let backend = EncodingKey::from_rsa_pem(bytes)
            .map_err(|error| map_backend_key_error(&error, "rsa_pem"))?;
        let rsa_modulus_bits = rsa_modulus_bits(backend.as_bytes());
        Ok(Self {
            family: KeyFamily::Rsa,
            backend,
            rsa_modulus_bits,
            ec_curve: None,
            rsa_der_kind: RsaDerKind::Private,
        })
    }

    /// 从 RSA PKCS#1 私钥 DER 字节构造签名密钥。
    ///
    /// 构造阶段执行非空、128 KiB 大小上限以及模数位宽/公私钥外形预检；其余 DER 语法错误
    /// 延迟到签发阶段返回密钥格式错误。输入语义固定为 RSA PKCS#1 私钥 DER。
    ///
    /// # Errors
    ///
    /// 输入为空返回 [`JwtError::InvalidKey`]；超过 128 KiB 返回 [`JwtError::InvalidConfig`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_jwt::JwtSigningKey;
    ///
    /// let _ = JwtSigningKey::from_rsa_der([0u8; 1]);
    /// ```
    pub fn from_rsa_der(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        validate_key_size(bytes, "rsa_der")?;
        let backend = EncodingKey::from_rsa_der(bytes);
        let (rsa_modulus_bits, rsa_der_kind) = inspect_rsa_der(bytes);
        Ok(Self {
            family: KeyFamily::Rsa,
            backend,
            rsa_modulus_bits,
            ec_curve: None,
            rsa_der_kind,
        })
    }

    /// 从 EC PKCS#8 私钥 PEM 构造 ECDSA 签名密钥。
    ///
    /// 仅接受 `PRIVATE KEY` 标签，不支持 SEC1 `EC PRIVATE KEY` 标签；输入上限为 128 KiB。
    ///
    /// # Errors
    ///
    /// 输入为空或标签不符返回 [`JwtError::InvalidKey`]；超过 128 KiB 返回
    /// [`JwtError::InvalidConfig`]；格式非法返回 [`JwtError::UnsupportedKeyFormat`]。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils_jwt::JwtSigningKey;
    ///
    /// let pem = std::fs::read("ec-private-pkcs8.pem")?;
    /// let _key = JwtSigningKey::from_ec_pem(pem)?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn from_ec_pem(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        validate_key_size(bytes, "ec_pem")?;
        validate_pem_label(bytes, &["PRIVATE KEY"], "ec_pem", true)?;
        let backend = EncodingKey::from_ec_pem(bytes)
            .map_err(|error| map_backend_key_error(&error, "ec_pem"))?;
        let ec_curve = ec_curve_from_private_der(backend.as_bytes());
        Ok(Self {
            family: KeyFamily::Ec,
            backend,
            rsa_modulus_bits: None,
            ec_curve,
            rsa_der_kind: RsaDerKind::Unknown,
        })
    }

    /// 从 EC PKCS#8 私钥 DER 字节构造 ECDSA 签名密钥。
    ///
    /// 构造期读取 PKCS#8 `AlgorithmIdentifier` 中的曲线元数据用于配置校验，其余结构错误
    /// 延迟到签发阶段；输入上限为 128 KiB。
    ///
    /// # Errors
    ///
    /// 输入为空返回 [`JwtError::InvalidKey`]；超过 128 KiB 返回 [`JwtError::InvalidConfig`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_jwt::JwtSigningKey;
    ///
    /// let _ = JwtSigningKey::from_ec_der([0u8; 1]);
    /// ```
    pub fn from_ec_der(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        validate_key_size(bytes, "ec_der")?;
        let backend = EncodingKey::from_ec_der(bytes);
        Ok(Self {
            family: KeyFamily::Ec,
            backend,
            rsa_modulus_bits: None,
            ec_curve: ec_curve_from_private_der(bytes),
            rsa_der_kind: RsaDerKind::Unknown,
        })
    }

    /// 从 Ed25519 PKCS#8 私钥 PEM 构造 EdDSA 签名密钥。
    ///
    /// 仅接受 `PRIVATE KEY` 标签内的 Ed25519 私钥，不支持 Ed448；输入上限为 128 KiB。
    ///
    /// # Errors
    ///
    /// 输入为空或标签不符返回 [`JwtError::InvalidKey`]；超过 128 KiB 返回
    /// [`JwtError::InvalidConfig`]；格式非法返回 [`JwtError::UnsupportedKeyFormat`]。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils_jwt::JwtSigningKey;
    ///
    /// let pem = std::fs::read("ed25519-private-pkcs8.pem")?;
    /// let _key = JwtSigningKey::from_ed_pem(pem)?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn from_ed_pem(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        validate_key_size(bytes, "ed_pem")?;
        validate_pem_label(bytes, &["PRIVATE KEY"], "ed_pem", true)?;
        let backend = EncodingKey::from_ed_pem(bytes)
            .map_err(|error| map_backend_key_error(&error, "ed_pem"))?;
        Ok(Self {
            family: KeyFamily::Ed,
            backend,
            rsa_modulus_bits: None,
            ec_curve: None,
            rsa_der_kind: RsaDerKind::Unknown,
        })
    }

    /// 从 Ed25519 PKCS#8 私钥 DER 字节构造 EdDSA 签名密钥。
    ///
    /// DER 结构错误延迟到签发阶段；输入上限为 128 KiB。
    ///
    /// # Errors
    ///
    /// 输入为空返回 [`JwtError::InvalidKey`]；超过 128 KiB 返回 [`JwtError::InvalidConfig`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_jwt::JwtSigningKey;
    ///
    /// let _ = JwtSigningKey::from_ed_der([0u8; 1]);
    /// ```
    pub fn from_ed_der(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        validate_key_size(bytes, "ed_der")?;
        let backend = EncodingKey::from_ed_der(bytes);
        Ok(Self {
            family: KeyFamily::Ed,
            backend,
            rsa_modulus_bits: None,
            ec_curve: None,
            rsa_der_kind: RsaDerKind::Unknown,
        })
    }

    /// 返回当前签名密钥所属的密钥族。
    pub(crate) const fn family(&self) -> KeyFamily {
        self.family
    }

    /// 返回底层 `jsonwebtoken::EncodingKey` 引用，仅供 crate 内部签发逻辑使用。
    pub(crate) const fn backend(&self) -> &EncodingKey {
        &self.backend
    }

    /// 返回已识别的 RSA 模数位宽（若适用）。
    pub(crate) const fn rsa_modulus_bits(&self) -> Option<usize> {
        self.rsa_modulus_bits
    }

    /// 返回已识别的 EC 命名曲线（若适用）。
    pub(crate) const fn ec_curve(&self) -> Option<EcCurve> {
        self.ec_curve
    }

    /// 判断当前密钥是否为误作为签名密钥传入的 RSA 公钥 DER。
    pub(crate) fn is_public_rsa_der(&self) -> bool {
        self.family == KeyFamily::Rsa && self.rsa_der_kind == RsaDerKind::Public
    }
}
