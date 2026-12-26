//! AES 模式元数据与共享最小输入长度契约。

/// AES 加解密模式。
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AesMode {
    /// AES-GCM：带认证的加密，12 字节 nonce、16 字节认证标签。推荐默认模式。
    Gcm,
    /// AES-CBC + PKCS#7：**无完整性认证**，16 字节 IV。仅用于与遗留系统互操作；
    /// 新系统应使用 [`Self::Gcm`]，且 CBC 场景必须由上层协议自行提供认证。
    CbcPkcs7,
}

impl AesMode {
    /// 返回本模式要求的 IV/nonce 字节长度（GCM 为 12，CBC-PKCS7 为 16）。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_crypto::AesMode;
    ///
    /// assert_eq!(AesMode::Gcm.iv_length(), 12);
    /// assert_eq!(AesMode::CbcPkcs7.iv_length(), 16);
    /// ```
    #[must_use]
    pub const fn iv_length(&self) -> usize {
        match self {
            Self::Gcm => 12,
            Self::CbcPkcs7 => 16,
        }
    }

    /// 返回本模式是否提供认证（完整性保护）。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_crypto::AesMode;
    ///
    /// assert!(AesMode::Gcm.is_authenticated());
    /// assert!(!AesMode::CbcPkcs7.is_authenticated());
    /// ```
    #[must_use]
    pub const fn is_authenticated(&self) -> bool {
        matches!(self, Self::Gcm)
    }

    /// 返回模式的稳定名称字符串。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_crypto::AesMode;
    ///
    /// assert_eq!(AesMode::Gcm.as_str(), "AES-GCM");
    /// assert_eq!(AesMode::CbcPkcs7.as_str(), "AES-CBC-PKCS7");
    /// ```
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Gcm => "AES-GCM",
            Self::CbcPkcs7 => "AES-CBC-PKCS7",
        }
    }

    /// 返回不含 IV/nonce 前缀的密文主体绝对最小字节长度（GCM 为 16 字节标签，CBC 为 16 字节块）。
    pub(super) const fn min_body_length(&self) -> usize {
        16
    }
}
