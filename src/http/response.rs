//! HTTP 响应类型。

use std::fmt;
use std::sync::Arc;

#[cfg(feature = "http-json")]
use serde::de::DeserializeOwned;

use super::HttpError;
use super::headers::HttpHeaders;

/// 已读取并受大小限制的 HTTP 响应。
#[derive(Clone)]
pub struct HttpResponse {
    /// 传输层解析出的 HTTP 状态码，4xx/5xx 不转为本地错误。
    status: u16,
    /// 有界响应头集合，通过 Arc 共享以消除缓存命中与 follower 分发时的整表深拷贝。
    headers: Arc<HttpHeaders>,
    /// 受响应预算限制的共享正文；克隆响应不会复制正文缓冲区。
    body: Arc<Vec<u8>>,
    /// 取得此响应时发起的总网络尝试次数；缓存命中保留原值。
    attempts: u32,
}

impl HttpResponse {
    /// 从已完成有界读取的传输结果建立响应，头与正文从此通过 Arc 共享。
    pub(super) fn new(status: u16, headers: HttpHeaders, body: Vec<u8>, attempts: u32) -> Self {
        Self {
            status,
            headers: Arc::new(headers),
            body: Arc::new(body),
            attempts,
        }
    }

    /// 返回 HTTP 状态码。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::http::{HttpClient, HttpConfig, HttpError, HttpMethod, HttpRequest};
    /// # fn main() -> Result<(), HttpError> {
    /// let client = HttpClient::new(HttpConfig::default())?;
    /// let response = client.execute(HttpRequest::new(
    ///     HttpMethod::Get,
    ///     "https://example.com/health",
    /// )?)?;
    /// let _status = response.status();
    /// # Ok(())
    /// # }
    /// ```
    pub fn status(&self) -> u16 {
        self.status
    }

    /// 返回状态码是否处于 2xx 成功范围。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::http::{HttpClient, HttpConfig, HttpError, HttpMethod, HttpRequest};
    /// # fn main() -> Result<(), HttpError> {
    /// let client = HttpClient::new(HttpConfig::default())?;
    /// let response = client.execute(HttpRequest::new(
    ///     HttpMethod::Get,
    ///     "https://example.com/health",
    /// )?)?;
    /// let _is_success = response.is_success();
    /// # Ok(())
    /// # }
    /// ```
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// 返回响应 Header。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::http::{HttpClient, HttpConfig, HttpError, HttpMethod, HttpRequest};
    /// # fn main() -> Result<(), HttpError> {
    /// let client = HttpClient::new(HttpConfig::default())?;
    /// let response = client.execute(HttpRequest::new(
    ///     HttpMethod::Get,
    ///     "https://example.com/health",
    /// )?)?;
    /// let _headers = response.headers();
    /// # Ok(())
    /// # }
    /// ```
    pub fn headers(&self) -> &HttpHeaders {
        &self.headers
    }

    /// 返回第一个同名响应 Header。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::http::{HttpClient, HttpConfig, HttpError, HttpMethod, HttpRequest};
    /// # fn main() -> Result<(), HttpError> {
    /// let client = HttpClient::new(HttpConfig::default())?;
    /// let response = client.execute(HttpRequest::new(
    ///     HttpMethod::Get,
    ///     "https://example.com/health",
    /// )?)?;
    /// let _content_type = response.header("content-type");
    /// # Ok(())
    /// # }
    /// ```
    pub fn header(&self, name: impl AsRef<[u8]>) -> Option<&[u8]> {
        self.headers.get(name)
    }

    /// 返回响应体字节。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::http::{HttpClient, HttpConfig, HttpError, HttpMethod, HttpRequest};
    /// # fn main() -> Result<(), HttpError> {
    /// let client = HttpClient::new(HttpConfig::default())?;
    /// let response = client.execute(HttpRequest::new(
    ///     HttpMethod::Get,
    ///     "https://example.com/bytes",
    /// )?)?;
    /// let _body: &[u8] = response.body();
    /// # Ok(())
    /// # }
    /// ```
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// 消费响应并返回拥有型响应体字节。
    ///
    /// 该方法适合字节快捷 API；响应头、状态码和尝试次数在消费后不再保留。响应体没有被
    /// 缓存或 single-flight 共享时直接取回底层缓冲区，存在其他共享者时才复制。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::http::{HttpClient, HttpConfig, HttpError, HttpMethod, HttpRequest};
    /// # #[cfg(feature = "http")]
    /// # fn main() -> Result<(), HttpError> {
    /// let client = HttpClient::new(HttpConfig::default())?;
    /// let response = client.execute(HttpRequest::new(
    ///     HttpMethod::Get,
    ///     "https://example.com/bytes",
    /// )?)?;
    /// let bytes: Vec<u8> = response.into_body();
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "http"))]
    /// # fn main() {}
    /// ```
    pub fn into_body(self) -> Vec<u8> {
        // 独占正文时移出缓冲区；缓存或 follower 仍持有正文时才为调用方复制。
        Arc::try_unwrap(self.body).unwrap_or_else(|body| (*body).clone())
    }

    /// 将响应体按严格 UTF-8 解码。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::http::{HttpClient, HttpConfig, HttpError, HttpMethod, HttpRequest};
    /// # fn main() -> Result<(), HttpError> {
    /// let client = HttpClient::new(HttpConfig::default())?;
    /// let response = client.execute(HttpRequest::new(
    ///     HttpMethod::Get,
    ///     "https://example.com/text",
    /// )?)?;
    /// let _text = response.text()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn text(&self) -> Result<&str, HttpError> {
        // 使用严格 UTF-8 校验，失败不把正文或解码器位置写入错误。
        std::str::from_utf8(&self.body).map_err(|_| HttpError::InvalidUtf8)
    }

    /// 返回记录在响应中的网络尝试次数。
    ///
    /// 网络响应会记录本次请求的实际尝试次数；完成缓存命中不会重新发起网络请求，返回的
    /// 是缓存项连同其原始尝试次数。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::http::{HttpClient, HttpConfig, HttpError, HttpMethod, HttpRequest};
    /// # fn main() -> Result<(), HttpError> {
    /// let client = HttpClient::new(HttpConfig::default())?;
    /// let response = client.execute(HttpRequest::new(
    ///     HttpMethod::Get,
    ///     "https://example.com/health",
    /// )?)?;
    /// let _attempts = response.attempts();
    /// # Ok(())
    /// # }
    /// ```
    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    /// 将响应体按 JSON 反序列化为调用方类型。
    ///
    /// 该方法需要启用 `http-json` feature；解析失败只返回稳定的
    /// [`HttpError::JsonDeserialize`]，不会暴露 Serde 的原始错误文本。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::http::{HttpClient, HttpConfig, HttpError, HttpMethod, HttpRequest};
    /// # #[cfg(feature = "http-json")]
    /// # fn main() -> Result<(), HttpError> {
    /// use serde::Deserialize;
    ///
    /// #[derive(Deserialize)]
    /// struct Health {
    ///     ok: bool,
    /// }
    ///
    /// let client = HttpClient::new(HttpConfig::default())?;
    /// let response = client.execute(HttpRequest::new(
    ///     HttpMethod::Get,
    ///     "https://example.com/health",
    /// )?)?;
    /// let health: Health = response.json()?;
    /// assert!(health.ok);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "http-json"))]
    /// # fn main() {}
    /// ```
    #[cfg(feature = "http-json")]
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, HttpError> {
        // 解析有界正文，抹去可能包含调用方数据的 Serde 错误详情。
        serde_json::from_slice(&self.body).map_err(|_| HttpError::JsonDeserialize)
    }
}

impl fmt::Debug for HttpResponse {
    /// 输出状态、header 统计、正文长度和尝试次数，不回显响应内容。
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
