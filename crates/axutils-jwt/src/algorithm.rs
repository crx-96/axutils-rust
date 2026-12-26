//! 支持的固定 JWS 签名算法抽象与编译期预编码 Header。
//!
//! 本模块维护全部 12 种受支持 JWS 算法（HMAC、RSA PKCS#1 v1.5、RSA-PSS、ECDSA P-256/P-384、
//! Ed25519），不暴露底层 `jsonwebtoken::Algorithm`，拒绝 `none`、ES512/P-521 与 Ed448。

use jsonwebtoken::Algorithm;

/// 本包支持的 JWS 签名算法集合。
///
/// 该枚举作为稳定公共抽象隔离底层加密库类型。解码时 Header 中的 `alg` 字段必须与初始化
/// 绑定的算法完全一致，不支持运行期按 Header 自动协商算法，也不支持 `none`、ES512 与 Ed448。
/// 枚举标注 `#[non_exhaustive]`，匹配时请保留通配分支。
///
/// # Examples
///
/// ```
/// use axutils_jwt::JwtAlgorithm;
///
/// let algorithm = JwtAlgorithm::Hs256;
/// assert_eq!(algorithm.as_str(), "HS256");
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JwtAlgorithm {
    /// HMAC-SHA256 对称签名算法。
    Hs256,
    /// HMAC-SHA384 对称签名算法。
    Hs384,
    /// HMAC-SHA512 对称签名算法。
    Hs512,
    /// RSA PKCS#1 v1.5 + SHA-256 非对称签名算法。
    Rs256,
    /// RSA PKCS#1 v1.5 + SHA-384 非对称签名算法。
    Rs384,
    /// RSA PKCS#1 v1.5 + SHA-512 非对称签名算法。
    Rs512,
    /// RSA-PSS + SHA-256 非对称签名算法。
    Ps256,
    /// RSA-PSS + SHA-384 非对称签名算法。
    Ps384,
    /// RSA-PSS + SHA-512 非对称签名算法。
    Ps512,
    /// ECDSA P-256（secp256r1）+ SHA-256 非对称签名算法。
    Es256,
    /// ECDSA P-384（secp384r1）+ SHA-384 非对称签名算法。
    Es384,
    /// Ed25519 EdDSA 非对称签名算法（不支持 Ed448）。
    Ed25519,
}

/// 算法对应的密钥族分类，用于构造期拦截跨族密钥误配。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyFamily {
    /// 对称共享密钥（HS256/HS384/HS512）。
    Hmac,
    /// RSA 密钥对（RS256/384/512 与 PS256/384/512）。
    Rsa,
    /// 椭圆曲线密钥对（ES256/ES384）。
    Ec,
    /// Ed25519 密钥对（EdDSA）。
    Ed,
}

/// 受支持的椭圆曲线命名曲线类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EcCurve {
    /// NIST P-256（secp256r1）曲线。
    P256,
    /// NIST P-384（secp384r1）曲线。
    P384,
}

impl JwtAlgorithm {
    /// 返回 JWS Header `alg` 字段对应的标准 RFC 7518 算法名称。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hs256 => "HS256",
            Self::Hs384 => "HS384",
            Self::Hs512 => "HS512",
            Self::Rs256 => "RS256",
            Self::Rs384 => "RS384",
            Self::Rs512 => "RS512",
            Self::Ps256 => "PS256",
            Self::Ps384 => "PS384",
            Self::Ps512 => "PS512",
            Self::Es256 => "ES256",
            Self::Es384 => "ES384",
            Self::Ed25519 => "EdDSA",
        }
    }

    /// 转换为后端 `jsonwebtoken::Algorithm`，借助穷尽匹配确保全变体一致映射。
    pub(crate) const fn backend(self) -> Algorithm {
        match self {
            Self::Hs256 => Algorithm::HS256,
            Self::Hs384 => Algorithm::HS384,
            Self::Hs512 => Algorithm::HS512,
            Self::Rs256 => Algorithm::RS256,
            Self::Rs384 => Algorithm::RS384,
            Self::Rs512 => Algorithm::RS512,
            Self::Ps256 => Algorithm::PS256,
            Self::Ps384 => Algorithm::PS384,
            Self::Ps512 => Algorithm::PS512,
            Self::Es256 => Algorithm::ES256,
            Self::Es384 => Algorithm::ES384,
            Self::Ed25519 => Algorithm::EdDSA,
        }
    }

    /// 返回当前签名算法所属的密钥族。
    pub(crate) const fn family(self) -> KeyFamily {
        match self {
            Self::Hs256 | Self::Hs384 | Self::Hs512 => KeyFamily::Hmac,
            Self::Rs256 | Self::Rs384 | Self::Rs512 | Self::Ps256 | Self::Ps384 | Self::Ps512 => {
                KeyFamily::Rsa
            }
            Self::Es256 | Self::Es384 => KeyFamily::Ec,
            Self::Ed25519 => KeyFamily::Ed,
        }
    }

    /// 返回标准 JWS Header `{"typ":"JWT","alg":"<name>"}` 的静态无填充 Base64URL 字符串。
    pub(crate) const fn encoded_header(self) -> &'static str {
        match self {
            Self::Hs256 => "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9",
            Self::Hs384 => "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzM4NCJ9",
            Self::Hs512 => "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzUxMiJ9",
            Self::Rs256 => "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9",
            Self::Rs384 => "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzM4NCJ9",
            Self::Rs512 => "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzUxMiJ9",
            Self::Ps256 => "eyJ0eXAiOiJKV1QiLCJhbGciOiJQUzI1NiJ9",
            Self::Ps384 => "eyJ0eXAiOiJKV1QiLCJhbGciOiJQUzM4NCJ9",
            Self::Ps512 => "eyJ0eXAiOiJKV1QiLCJhbGciOiJQUzUxMiJ9",
            Self::Es256 => "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiJ9",
            Self::Es384 => "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzM4NCJ9",
            Self::Ed25519 => "eyJ0eXAiOiJKV1QiLCJhbGciOiJFZERTQSJ9",
        }
    }

    /// 返回 HMAC 算法要求的最小共享密钥字节数；非 HMAC 算法返回 `None`。
    pub(crate) const fn hmac_minimum_secret_length(self) -> Option<usize> {
        match self {
            Self::Hs256 => Some(32),
            Self::Hs384 => Some(48),
            Self::Hs512 => Some(64),
            _ => None,
        }
    }
}
