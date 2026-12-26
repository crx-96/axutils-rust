//! 拥有型 JWT 验证密钥封装，支持 HMAC 与 RSA/EC/Ed25519 公钥 PEM/DER 输入。

use std::fmt;

use jsonwebtoken::{Algorithm, DecodingKey, crypto::rust_crypto};

use super::shared::{
    MAX_HMAC_SECRET_BYTES, MAX_KEY_BYTES, RsaDerKind, ec_curve_from_public_point, inspect_rsa_der,
    map_backend_key_error, rsa_modulus_bits, validate_key_size, validate_pem_label,
};
use crate::{
    algorithm::{EcCurve, KeyFamily},
    error::JwtError,
};

/// 拥有型 JWT 验证密钥。
///
/// 验证服务可仅持有公钥而无需私钥。该类型不实现 `Clone` 且不暴露读取原始密钥字节的 API，
/// `Display` 与 `Debug` 仅输出密钥族分类。构造期拒绝私钥 PEM 标签，并强制 Ed25519
/// raw 公钥为精确 32 字节；对于延迟校验的 DER 输入，验签阶段将无效 RSA 公钥结构或无效
/// SEC1 公钥点归类为 `JwtError::UnsupportedKeyFormat { kind: "verification_key" }`。
///
/// # Examples
///
/// ```
/// use axutils_jwt::{JwtError, JwtVerificationKey};
///
/// let key = JwtVerificationKey::from_hmac_secret([0x11; 32])?;
/// assert_eq!(format!("{key}"), "JwtVerificationKey(Hmac)");
/// # Ok::<(), JwtError>(())
/// ```
pub struct JwtVerificationKey {
    /// 密钥所属的算法族。
    family: KeyFamily,
    /// 底层 `jsonwebtoken` 解码密钥。
    backend: DecodingKey,
    /// 已解析出的 RSA 模数位宽（仅 RSA 密钥适用）。
    rsa_modulus_bits: Option<usize>,
    /// 已解析出的 EC 命名曲线（仅 EC 密钥适用）。
    ec_curve: Option<EcCurve>,
    /// 从 PKCS#1 RSA DER 识别出的公私钥外形（验签阶段用于拦截非法或私钥 DER）。
    rsa_der_kind: RsaDerKind,
}

impl fmt::Debug for JwtVerificationKey {
    /// 仅展示密钥族并将密钥内容脱敏为 `"[redacted]"`。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JwtVerificationKey")
            .field("family", &self.family)
            .field("key", &"[redacted]")
            .finish()
    }
}

impl fmt::Display for JwtVerificationKey {
    /// 仅输出脱敏后的密钥族名称。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "JwtVerificationKey({:?})", self.family)
    }
}

impl JwtVerificationKey {
    /// 从原始 HMAC 共享密钥字节构造验证密钥。
    ///
    /// 密钥不能为空且最多 4096 字节；不同 HS 算法要求的最小长度在配置构造阶段校验。
    ///
    /// # Errors
    ///
    /// 密钥为空或超过 4096 字节时返回 [`JwtError::InvalidKey`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_jwt::{JwtError, JwtVerificationKey};
    ///
    /// let _key = JwtVerificationKey::from_hmac_secret([0x22; 32])?;
    /// # Ok::<(), JwtError>(())
    /// ```
    pub fn from_hmac_secret(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        if bytes.is_empty() || bytes.len() > MAX_HMAC_SECRET_BYTES {
            return Err(JwtError::InvalidKey {
                kind: "hmac_secret",
            });
        }
        let backend = DecodingKey::from_secret(bytes)
            .map_err(|error| map_backend_key_error(&error, "hmac_secret"))?;
        Ok(Self {
            family: KeyFamily::Hmac,
            backend,
            rsa_modulus_bits: None,
            ec_curve: None,
            rsa_der_kind: RsaDerKind::Unknown,
        })
    }

    /// 从 RSA PKCS#1 或 SubjectPublicKeyInfo 公钥 PEM 构造验证密钥。
    ///
    /// 仅接受 `RSA PUBLIC KEY` 或包含 RSA 公钥的 `PUBLIC KEY` 标签，私钥标签在构造期拒绝；
    /// 输入上限为 128 KiB。
    ///
    /// # Errors
    ///
    /// 输入为空或标签角色不符返回 [`JwtError::InvalidKey`]；超过 128 KiB 返回
    /// [`JwtError::InvalidConfig`]；格式非法返回 [`JwtError::UnsupportedKeyFormat`]。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils_jwt::JwtVerificationKey;
    ///
    /// let pem = std::fs::read("rsa-public.pem")?;
    /// let _key = JwtVerificationKey::from_rsa_pem(pem)?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn from_rsa_pem(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        validate_key_size(bytes, "rsa_pem")?;
        validate_pem_label(bytes, &["RSA PUBLIC KEY", "PUBLIC KEY"], "rsa_pem", false)?;
        let backend = DecodingKey::from_rsa_pem(bytes)
            .map_err(|error| map_backend_key_error(&error, "rsa_pem"))?;
        let rsa_modulus_bits = backend.try_get_as_bytes().ok().and_then(rsa_modulus_bits);
        Ok(Self {
            family: KeyFamily::Rsa,
            backend,
            rsa_modulus_bits,
            ec_curve: None,
            rsa_der_kind: RsaDerKind::Public,
        })
    }

    /// 从 RSA PKCS#1 公钥 DER 字节构造验证密钥。
    ///
    /// 构造期执行非空、128 KiB 大小上限以及模数位宽/公私钥外形预检；无效结构或角色错误
    /// 延迟到验签阶段返回 `UnsupportedKeyFormat { kind: "verification_key" }`。输入语义固定
    /// 为 RSA PKCS#1 公钥 DER。
    ///
    /// # Errors
    ///
    /// 输入为空返回 [`JwtError::InvalidKey`]；超过 128 KiB 返回 [`JwtError::InvalidConfig`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_jwt::JwtVerificationKey;
    ///
    /// let _ = JwtVerificationKey::from_rsa_der([0u8; 1]);
    /// ```
    pub fn from_rsa_der(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        validate_key_size(bytes, "rsa_der")?;
        let backend = DecodingKey::from_rsa_der(bytes);
        let (rsa_modulus_bits, rsa_der_kind) = inspect_rsa_der(bytes);
        Ok(Self {
            family: KeyFamily::Rsa,
            backend,
            rsa_modulus_bits,
            ec_curve: None,
            rsa_der_kind,
        })
    }

    /// 从 ECDSA 公钥 PEM 构造验证密钥。
    ///
    /// 仅接受 PKCS#8 `PUBLIC KEY` 标签，拒绝私钥与 SEC1 私钥标签；输入上限为 128 KiB。
    ///
    /// # Errors
    ///
    /// 输入为空或标签不符返回 [`JwtError::InvalidKey`]；超过 128 KiB 返回
    /// [`JwtError::InvalidConfig`]；格式非法返回 [`JwtError::UnsupportedKeyFormat`]。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils_jwt::JwtVerificationKey;
    ///
    /// let pem = std::fs::read("ec-public.pem")?;
    /// let _key = JwtVerificationKey::from_ec_pem(pem)?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn from_ec_pem(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        validate_key_size(bytes, "ec_pem")?;
        validate_pem_label(bytes, &["PUBLIC KEY"], "ec_pem", false)?;
        let backend = DecodingKey::from_ec_pem(bytes)
            .map_err(|error| map_backend_key_error(&error, "ec_pem"))?;
        let ec_curve =
            ec_curve_from_public_point(backend.try_get_as_bytes().ok().unwrap_or_default());
        Ok(Self {
            family: KeyFamily::Ec,
            backend,
            rsa_modulus_bits: None,
            ec_curve,
            rsa_der_kind: RsaDerKind::Unknown,
        })
    }

    /// 从 SEC1 编码公钥点字节构造 ECDSA 验证密钥。
    ///
    /// 验签阶段会按配置曲线校验 SEC1 公钥点及坐标有效性，无效时返回
    /// `JwtError::UnsupportedKeyFormat { kind: "verification_key" }`；公钥合法但签名不匹配
    /// 时返回 `JwtError::InvalidToken { segment: "token" }`。不支持 SubjectPublicKeyInfo DER。
    ///
    /// # Errors
    ///
    /// 输入为空返回 [`JwtError::InvalidKey`]；超过 128 KiB 返回 [`JwtError::InvalidConfig`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_jwt::JwtVerificationKey;
    ///
    /// let _ = JwtVerificationKey::from_ec_der([0u8; 1]);
    /// ```
    pub fn from_ec_der(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        validate_key_size(bytes, "ec_der")?;
        let backend = DecodingKey::from_ec_der(bytes);
        let ec_curve = ec_curve_from_public_point(bytes);
        Ok(Self {
            family: KeyFamily::Ec,
            backend,
            rsa_modulus_bits: None,
            ec_curve,
            rsa_der_kind: RsaDerKind::Unknown,
        })
    }

    /// 从 Ed25519 公钥 PEM 构造 EdDSA 验证密钥。
    ///
    /// 仅接受 Ed25519 `PUBLIC KEY`，拒绝 Ed448、私钥或证书；输入上限为 128 KiB。
    ///
    /// # Errors
    ///
    /// 输入为空或标签不符返回 [`JwtError::InvalidKey`]；超过 128 KiB 返回
    /// [`JwtError::InvalidConfig`]；公钥长度不为 32 字节或格式非法返回
    /// [`JwtError::UnsupportedKeyFormat`]。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils_jwt::JwtVerificationKey;
    ///
    /// let pem = std::fs::read("ed25519-public.pem")?;
    /// let _key = JwtVerificationKey::from_ed_pem(pem)?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn from_ed_pem(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        validate_key_size(bytes, "ed_pem")?;
        validate_pem_label(bytes, &["PUBLIC KEY"], "ed_pem", false)?;
        let backend = DecodingKey::from_ed_pem(bytes)
            .map_err(|error| map_backend_key_error(&error, "ed_pem"))?;
        let length = backend
            .try_get_as_bytes()
            .map(|bytes| bytes.len())
            .unwrap_or_default();
        if length != 32 {
            return Err(JwtError::UnsupportedKeyFormat {
                kind: "ed_public_pem",
            });
        }
        Ok(Self {
            family: KeyFamily::Ed,
            backend,
            rsa_modulus_bits: None,
            ec_curve: None,
            rsa_der_kind: RsaDerKind::Unknown,
        })
    }

    /// 从精确 32 字节的 Ed25519 raw 公钥构造 EdDSA 验证密钥。
    ///
    /// 在调用底层库前强制校验精确长度，避免短切片触发后端异常；长度非 32 字节一律返回
    /// [`JwtError::UnsupportedKeyFormat`]。
    ///
    /// # Errors
    ///
    /// 输入超过 128 KiB 返回 [`JwtError::InvalidConfig`]；长度不等于 32 字节返回
    /// [`JwtError::UnsupportedKeyFormat`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_jwt::{JwtError, JwtVerificationKey};
    ///
    /// let _key = JwtVerificationKey::from_ed_der([0x33; 32])?;
    /// # Ok::<(), JwtError>(())
    /// ```
    pub fn from_ed_der(input: impl AsRef<[u8]>) -> Result<Self, JwtError> {
        let bytes = input.as_ref();
        if bytes.len() > MAX_KEY_BYTES {
            return Err(JwtError::InvalidConfig { field: "key_size" });
        }
        if bytes.len() != 32 {
            return Err(JwtError::UnsupportedKeyFormat {
                kind: "ed_public_der",
            });
        }
        Ok(Self {
            family: KeyFamily::Ed,
            backend: DecodingKey::from_ed_der(bytes),
            rsa_modulus_bits: None,
            ec_curve: None,
            rsa_der_kind: RsaDerKind::Unknown,
        })
    }

    /// 返回当前验证密钥所属的密钥族。
    pub(crate) const fn family(&self) -> KeyFamily {
        self.family
    }

    /// 返回底层 `jsonwebtoken::DecodingKey` 引用，仅供 crate 内部验签逻辑使用。
    pub(crate) const fn backend(&self) -> &DecodingKey {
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

    /// 在首次验签时校验延迟验证公钥的结构有效性，区分密钥格式错误与令牌签名错误。
    pub(crate) fn validate_for_decode(&self, algorithm: Algorithm) -> Result<(), JwtError> {
        match self.family {
            // RSA 构造期已判定 PKCS#1 外形与模数下限，非公钥外形直接报密钥格式错误。
            KeyFamily::Rsa if self.rsa_der_kind != RsaDerKind::Public => {
                Err(JwtError::UnsupportedKeyFormat {
                    kind: "verification_key",
                })
            }
            // 使用 RustCrypto 验证工厂解析 SEC1 公钥点与坐标，避免将畸形公钥与验签失败混淆。
            KeyFamily::Ec => {
                (rust_crypto::DEFAULT_PROVIDER.verifier_factory)(&algorithm, &self.backend)
                    .map(|_| ())
                    .map_err(|error| map_backend_key_error(&error, "verification_key"))
            }
            _ => Ok(()),
        }
    }
}
