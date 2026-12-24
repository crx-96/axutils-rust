use jsonwebtoken::Algorithm;

/// JWT 首期支持的签名算法。
///
/// 该枚举是本 crate 的稳定抽象，不把 `jsonwebtoken` 的算法类型暴露给调用方。
/// Header 中的算法始终必须与初始化时的值完全一致；不支持 `none`、ES512、P-521 和
/// Ed448。枚举使用 `#[non_exhaustive]`，调用方匹配时应保留 wildcard 分支。
///
/// # Examples
///
/// ```
/// use axutils::jwt::JwtAlgorithm;
///
/// let algorithm = JwtAlgorithm::Hs256;
/// assert_eq!(algorithm, JwtAlgorithm::Hs256);
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JwtAlgorithm {
    /// HMAC with SHA-256.
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::jwt::JwtAlgorithm;
    ///
    /// let _algorithm = JwtAlgorithm::Hs256;
    /// ```
    Hs256,
    /// HMAC with SHA-384.
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::jwt::JwtAlgorithm;
    ///
    /// let _algorithm = JwtAlgorithm::Hs384;
    /// ```
    Hs384,
    /// HMAC with SHA-512.
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::jwt::JwtAlgorithm;
    ///
    /// let _algorithm = JwtAlgorithm::Hs512;
    /// ```
    Hs512,
    /// RSA PKCS#1 v1.5 with SHA-256.
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::jwt::JwtAlgorithm;
    ///
    /// let _algorithm = JwtAlgorithm::Rs256;
    /// ```
    Rs256,
    /// RSA PKCS#1 v1.5 with SHA-384.
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::jwt::JwtAlgorithm;
    ///
    /// let _algorithm = JwtAlgorithm::Rs384;
    /// ```
    Rs384,
    /// RSA PKCS#1 v1.5 with SHA-512.
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::jwt::JwtAlgorithm;
    ///
    /// let _algorithm = JwtAlgorithm::Rs512;
    /// ```
    Rs512,
    /// RSA-PSS with SHA-256.
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::jwt::JwtAlgorithm;
    ///
    /// let _algorithm = JwtAlgorithm::Ps256;
    /// ```
    Ps256,
    /// RSA-PSS with SHA-384.
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::jwt::JwtAlgorithm;
    ///
    /// let _algorithm = JwtAlgorithm::Ps384;
    /// ```
    Ps384,
    /// RSA-PSS with SHA-512.
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::jwt::JwtAlgorithm;
    ///
    /// let _algorithm = JwtAlgorithm::Ps512;
    /// ```
    Ps512,
    /// ECDSA P-256 with SHA-256.
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::jwt::JwtAlgorithm;
    ///
    /// let _algorithm = JwtAlgorithm::Es256;
    /// ```
    Es256,
    /// ECDSA P-384 with SHA-384.
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::jwt::JwtAlgorithm;
    ///
    /// let _algorithm = JwtAlgorithm::Es384;
    /// ```
    Es384,
    /// Ed25519 EdDSA. Ed448 is not supported.
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::jwt::JwtAlgorithm;
    ///
    /// let _algorithm = JwtAlgorithm::Ed25519;
    /// ```
    Ed25519,
}

/// The key family needed by a supported algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyFamily {
    Hmac,
    Rsa,
    Ec,
    Ed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EcCurve {
    P256,
    P384,
}

impl JwtAlgorithm {
    /// 转换为后端 `jsonwebtoken::Algorithm`，依赖 crate 内部穷尽匹配保证全变体映射。
    pub(crate) fn backend(self) -> Algorithm {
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

    /// 返回签名算法所属的密钥族。
    pub(crate) fn family(self) -> KeyFamily {
        match self {
            Self::Hs256 | Self::Hs384 | Self::Hs512 => KeyFamily::Hmac,
            Self::Rs256 | Self::Rs384 | Self::Rs512 | Self::Ps256 | Self::Ps384 | Self::Ps512 => {
                KeyFamily::Rsa
            }
            Self::Es256 | Self::Es384 => KeyFamily::Ec,
            Self::Ed25519 => KeyFamily::Ed,
        }
    }

    /// 返回 JWS Header `alg` 字段对应的标准名称。
    pub(crate) fn name(self) -> &'static str {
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

    /// 返回标准 JWS Header `{"typ":"JWT","alg":"<name>"}` 的编译期 Base64URL 无填充编码。
    pub(crate) fn encoded_header(self) -> &'static str {
        const HS256: [u8; 36] = encode_fixed_header(b"HS256");
        const HS384: [u8; 36] = encode_fixed_header(b"HS384");
        const HS512: [u8; 36] = encode_fixed_header(b"HS512");
        const RS256: [u8; 36] = encode_fixed_header(b"RS256");
        const RS384: [u8; 36] = encode_fixed_header(b"RS384");
        const RS512: [u8; 36] = encode_fixed_header(b"RS512");
        const PS256: [u8; 36] = encode_fixed_header(b"PS256");
        const PS384: [u8; 36] = encode_fixed_header(b"PS384");
        const PS512: [u8; 36] = encode_fixed_header(b"PS512");
        const ES256: [u8; 36] = encode_fixed_header(b"ES256");
        const ES384: [u8; 36] = encode_fixed_header(b"ES384");
        const EDDSA: [u8; 36] = encode_fixed_header(b"EdDSA");

        let bytes = match self {
            Self::Hs256 => &HS256,
            Self::Hs384 => &HS384,
            Self::Hs512 => &HS512,
            Self::Rs256 => &RS256,
            Self::Rs384 => &RS384,
            Self::Rs512 => &RS512,
            Self::Ps256 => &PS256,
            Self::Ps384 => &PS384,
            Self::Ps512 => &PS512,
            Self::Es256 => &ES256,
            Self::Es384 => &ES384,
            Self::Ed25519 => &EDDSA,
        };
        core::str::from_utf8(bytes).expect("precomputed JWT header is pure ASCII")
    }

    pub(crate) fn hmac_minimum_secret_length(self) -> Option<usize> {
        match self {
            Self::Hs256 => Some(32),
            Self::Hs384 => Some(48),
            Self::Hs512 => Some(64),
            _ => None,
        }
    }
}

/// 在编译期将固定的 27 字节 JWS Header JSON 编码为 36 字节无填充 Base64URL。
const fn encode_fixed_header(alg: &[u8; 5]) -> [u8; 36] {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    const PREFIX: &[u8; 20] = br#"{"typ":"JWT","alg":""#;
    let mut raw = [0u8; 27];
    let mut i = 0;
    while i < 20 {
        raw[i] = PREFIX[i];
        i += 1;
    }
    let mut j = 0;
    while j < 5 {
        raw[20 + j] = alg[j];
        j += 1;
    }
    raw[25] = b'"';
    raw[26] = b'}';

    let mut out = [0u8; 36];
    let mut src = 0;
    let mut dst = 0;
    while src < 27 {
        let b0 = raw[src];
        let b1 = raw[src + 1];
        let b2 = raw[src + 2];
        out[dst] = ALPHABET[(b0 >> 2) as usize];
        out[dst + 1] = ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize];
        out[dst + 2] = ALPHABET[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize];
        out[dst + 3] = ALPHABET[(b2 & 0x3f) as usize];
        src += 3;
        dst += 4;
    }
    out
}
