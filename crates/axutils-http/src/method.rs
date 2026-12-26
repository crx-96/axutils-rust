//! 经过 HTTP token 校验的请求方法模型（[`HttpMethod`] 与 [`MethodToken`]）。
//!
//! [`MethodToken`] 私有化内部字符串字段，彻底杜绝外部绕过校验直接构造携带非法字符（如 CRLF）的自定义方法。

use std::{fmt, str::FromStr};

use crate::{error::HttpError, headers::is_token_byte};

/// 自定义 HTTP 方法 token 的最大字节长度。
const MAX_METHOD_TOKEN_BYTES: usize = 64;

/// 经 RFC 9110 HTTP token 规则校验的不可变自定义方法名。
///
/// 内部字段私有，确保任何 [`MethodToken`] 实例均已通过非空、长度上限（64 字节）与
/// ASCII token 字符集校验。
///
/// # Examples
///
/// ```
/// use axutils_http::{HttpError, MethodToken};
///
/// let token = MethodToken::new("PURGE")?;
/// assert_eq!(token.as_str(), "PURGE");
/// assert!(MethodToken::new("BAD\r\nMETHOD").is_err());
/// # Ok::<(), HttpError>(())
/// ```
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct MethodToken(String);

impl MethodToken {
    /// 校验并构造一个自定义 HTTP 方法 token。
    ///
    /// # Errors
    ///
    /// 输入为空、超过 64 字节或包含非 RFC 9110 `tchar` 字节时，返回
    /// `HttpError::InvalidRequest { field: "method" }`。
    pub fn new(value: impl AsRef<str>) -> Result<Self, HttpError> {
        let value = value.as_ref();
        if value.is_empty()
            || value.len() > MAX_METHOD_TOKEN_BYTES
            || !value.as_bytes().iter().copied().all(is_token_byte)
        {
            return Err(HttpError::InvalidRequest { field: "method" });
        }
        Ok(Self(value.to_owned()))
    }

    /// 返回经过校验的原始方法 token 字符串切片。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for MethodToken {
    /// 以字符串切片视图借用方法 token。
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for MethodToken {
    /// 输出已校验的方法 token 文本。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// 受支持的 HTTP 请求方法。
///
/// 标准方法以固定变体表示；扩展方法必须通过 [`MethodToken`] 封装，无法绕过 token 校验构造。
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum HttpMethod {
    /// GET 方法（默认可安全重试与单飞合并）。
    Get,
    /// HEAD 方法（默认可安全重试与单飞合并）。
    Head,
    /// POST 方法。
    Post,
    /// PUT 方法。
    Put,
    /// PATCH 方法。
    Patch,
    /// DELETE 方法。
    Delete,
    /// OPTIONS 方法（默认可安全重试与单飞合并）。
    Options,
    /// TRACE 方法。
    Trace,
    /// CONNECT 方法。
    Connect,
    /// 经 [`MethodToken`] 校验的扩展 HTTP 方法。
    Custom(MethodToken),
}

impl HttpMethod {
    /// 校验并构造 HTTP 方法；标准大写方法自动收敛到对应枚举变体。
    ///
    /// # Errors
    ///
    /// 方法名为空、超长或含非法 token 字符时返回 `HttpError::InvalidRequest { field: "method" }`。
    pub fn custom(value: impl AsRef<str>) -> Result<Self, HttpError> {
        let value = value.as_ref();
        let token = MethodToken::new(value)?;
        Ok(match token.as_str() {
            "GET" => Self::Get,
            "HEAD" => Self::Head,
            "POST" => Self::Post,
            "PUT" => Self::Put,
            "PATCH" => Self::Patch,
            "DELETE" => Self::Delete,
            "OPTIONS" => Self::Options,
            "TRACE" => Self::Trace,
            "CONNECT" => Self::Connect,
            _ => Self::Custom(token),
        })
    }

    /// 返回线上发送的方法 token 字符串。
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Options => "OPTIONS",
            Self::Trace => "TRACE",
            Self::Connect => "CONNECT",
            Self::Custom(token) => token.as_str(),
        }
    }

    /// 返回是否属于默认允许重试与单飞合并的无副作用安全方法集合。
    #[must_use]
    pub const fn is_idempotent_safe(&self) -> bool {
        matches!(self, Self::Get | Self::Head | Self::Options)
    }

    /// 返回用于脱敏观测事件的静态方法标签（自定义方法统一收敛为 `"custom"`）。
    #[cfg(feature = "tracing")]
    pub(crate) const fn telemetry_label(&self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Options => "OPTIONS",
            Self::Trace => "TRACE",
            Self::Connect => "CONNECT",
            Self::Custom(_) => "custom",
        }
    }
}

impl fmt::Display for HttpMethod {
    /// 输出线上的方法 token。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for HttpMethod {
    type Err = HttpError;

    /// 通过 [`Self::custom`] 解析标准或扩展 HTTP 方法。
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::custom(value)
    }
}
