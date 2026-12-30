//! 基于 [`bytes::Bytes`] 零拷贝共享的受限 HTTP 响应类型（[`HttpResponse`]）。

use std::{fmt, sync::Arc};

use bytes::Bytes;
#[cfg(feature = "json")]
use serde::de::DeserializeOwned;

use crate::{error::HttpError, headers::HttpHeaders};

/// 已完成有界读取的 HTTP 响应。
///
/// 响应头通过 [`Arc`] 共享，响应体直接持有 [`Bytes`]；因此在完成缓存命中或
/// single-flight 向多名 Follower 广播克隆时，均为 O(1) 零字节拷贝。
#[derive(Clone)]
pub struct HttpResponse {
    /// 服务端返回的 HTTP 状态码（4xx/5xx 原样保留，不自动转为错误）。
    status: u16,
    /// 共享只读的响应头集合。
    headers: Arc<HttpHeaders>,
    /// 受响应体预算限制的零拷贝共享字节缓冲区。
    body: Bytes,
    /// 获取本次响应时累计发起的网络尝试次数（缓存命中保留原始次数）。
    attempts: u32,
}

impl HttpResponse {
    /// 从有界读取完成的传输结果构造响应。
    pub(crate) fn new(status: u16, headers: HttpHeaders, body: Bytes, attempts: u32) -> Self {
        Self {
            status,
            headers: Arc::new(headers),
            body,
            attempts,
        }
    }

    /// 返回 HTTP 状态码。
    #[must_use]
    pub const fn status(&self) -> u16 {
        self.status
    }

    /// 判断状态码是否处于 2xx 成功范围。
    #[must_use]
    pub const fn is_success(&self) -> bool {
        self.status >= 200 && self.status < 300
    }

    /// 判断状态码是否处于 3xx 重定向范围。
    #[must_use]
    pub const fn is_redirection(&self) -> bool {
        self.status >= 300 && self.status < 400
    }

    /// 判断状态码是否处于 4xx 客户端错误范围。
    #[must_use]
    pub const fn is_client_error(&self) -> bool {
        self.status >= 400 && self.status < 500
    }

    /// 判断状态码是否处于 5xx 服务端错误范围。
    #[must_use]
    pub const fn is_server_error(&self) -> bool {
        self.status >= 500 && self.status < 600
    }

    /// 若状态码处于 2xx 成功范围则原样返回 `Ok(self)`，否则转为脱敏的 [`HttpError::HttpStatus`]。
    ///
    /// # Errors
    ///
    /// 状态码不在 `200..=299` 时返回 `HttpError::HttpStatus { status }`。
    pub fn error_for_status(self) -> Result<Self, HttpError> {
        if self.is_success() {
            Ok(self)
        } else {
            Err(HttpError::HttpStatus {
                status: self.status,
            })
        }
    }

    /// 返回响应头集合引用。
    #[must_use]
    pub fn headers(&self) -> &HttpHeaders {
        &self.headers
    }

    /// 按 ASCII 忽略大小写查找首个同名响应头值。
    #[must_use]
    pub fn header(&self, name: impl AsRef<[u8]>) -> Option<&[u8]> {
        self.headers.get(name)
    }

    /// 按 ASCII 忽略大小写查找首个同名响应头并按严格 UTF-8 解码。
    ///
    /// # Errors
    ///
    /// 对应头存在但包含非法 UTF-8 字节时返回 [`HttpError::InvalidUtf8`]。
    pub fn header_str(&self, name: impl AsRef<[u8]>) -> Result<Option<&str>, HttpError> {
        self.headers
            .get(name)
            .map(|value| std::str::from_utf8(value).map_err(|_| HttpError::InvalidUtf8))
            .transpose()
    }

    /// 以字节切片形式借用响应体。
    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// O(1) 零拷贝克隆底层响应体 [`Bytes`]。
    #[must_use]
    pub fn bytes(&self) -> Bytes {
        self.body.clone()
    }

    /// 消费响应并零拷贝取回底层 [`Bytes`]。
    #[must_use]
    pub fn into_bytes(self) -> Bytes {
        self.body
    }

    /// 消费响应并返回拥有型 `Vec<u8>`（若无其他共享者则尽可能复用底层缓冲区）。
    #[must_use]
    pub fn into_body(self) -> Vec<u8> {
        self.body.to_vec()
    }

    /// 按严格 UTF-8 解码响应体文本。
    ///
    /// # Errors
    ///
    /// 响应体含非法 UTF-8 字节序列时返回 [`HttpError::InvalidUtf8`]。
    pub fn text(&self) -> Result<&str, HttpError> {
        std::str::from_utf8(&self.body).map_err(|_| HttpError::InvalidUtf8)
    }

    /// 返回记录在响应中的实际网络尝试次数。
    #[must_use]
    pub const fn attempts(&self) -> u32 {
        self.attempts
    }

    /// 将响应体按 JSON 反序列化为目标类型（需启用 `json` feature）。
    ///
    /// # Errors
    ///
    /// 反序列化失败返回脱敏的 [`HttpError::JsonDeserialize`]，不透传 Serde 底层错误详情。
    #[cfg(feature = "json")]
    #[cfg_attr(docsrs, doc(cfg(feature = "json")))]
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, HttpError> {
        serde_json::from_slice(&self.body).map_err(|_| HttpError::JsonDeserialize)
    }
}

impl fmt::Debug for HttpResponse {
    /// 仅打印状态码、Header 统计、正文长度与尝试次数，不回显响应内容。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("body_len", &self.body.len())
            .field("attempts", &self.attempts)
            .finish()
    }
}
