//! `reqwest` 异步底层传输适配：客户端构造、单跳发送、流式有界读取与脱敏错误分类。

use std::time::Duration;

use bytes::BytesMut;
use reqwest::{
    Certificate as ReqwestCertificate, Client as ReqwestClient, Error as ReqwestError,
    Method as AsyncMethod, Response as ReqwestResponse,
    header::{HeaderName, HeaderValue},
    redirect::Policy as RedirectPolicy,
    retry as reqwest_retry,
};

use crate::{
    config::HttpConfig,
    error::{HttpError, HttpTransportErrorKind},
    headers::HttpHeaders,
    prepared::{AttemptError, HopRequest},
    response::HttpResponse,
};

/// 按不可变 [`HttpConfig`] 构造关闭代理、重定向、隐式重试与自动解压的 `reqwest` 客户端。
pub(super) fn build_reqwest_client(config: &HttpConfig) -> Result<ReqwestClient, HttpError> {
    let mut builder = ReqwestClient::builder()
        .redirect(RedirectPolicy::none())
        .referer(false)
        .retry(reqwest_retry::never())
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .timeout(config.request_timeout())
        .connect_timeout(config.connect_timeout())
        .pool_idle_timeout(config.idle_connection_timeout())
        .pool_max_idle_per_host(config.max_idle_connections_per_host());

    if !config.custom_root_cas().is_empty() {
        let mut certs = Vec::with_capacity(config.custom_root_cas().len());
        for pem in config.custom_root_cas() {
            let cert = ReqwestCertificate::from_pem(pem).map_err(|_| HttpError::ClientBuild)?;
            certs.push(cert);
        }
        builder = builder.tls_certs_only(certs);
    }

    builder.build().map_err(|_| HttpError::ClientBuild)
}

/// 发起单次 `reqwest` 异步网络请求；请求体经 `Bytes::clone()` O(1) 零拷贝移交。
pub(super) async fn run_async_attempt(
    client: &ReqwestClient,
    hop: &HopRequest,
    remaining: Duration,
) -> Result<ReqwestResponse, AttemptError> {
    let method = AsyncMethod::from_bytes(hop.method.as_str().as_bytes())
        .map_err(|_| AttemptError::Local(HttpError::InvalidRequest { field: "method" }))?;
    let mut builder = client.request(method, hop.url.as_str()).timeout(remaining);
    for entry in hop.headers.entries() {
        let name = HeaderName::from_bytes(entry.name.as_bytes())
            .map_err(|_| AttemptError::Local(HttpError::InvalidHeaderName))?;
        let value = HeaderValue::from_bytes(&entry.value)
            .map_err(|_| AttemptError::Local(HttpError::InvalidHeaderValue))?;
        builder = builder.header(name, value);
    }
    if let Some(body) = &hop.body {
        builder = builder.body(body.clone());
    }
    builder
        .send()
        .await
        .map_err(|error| AttemptError::Transport(map_reqwest_error(&error)))
}

/// 按 chunk 流式读取受限异步响应体，并以 [`BytesMut::freeze`] 零拷贝转为 [`bytes::Bytes`]。
pub(super) async fn read_async_response(
    mut response: ReqwestResponse,
    limit: usize,
    attempts: u32,
) -> Result<HttpResponse, AttemptError> {
    let status = response.status().as_u16();
    let mut headers = HttpHeaders::new();
    for (name, value) in response.headers() {
        headers
            .append_internal(name.as_str(), value.as_bytes())
            .map_err(AttemptError::Local)?;
    }
    let content_length = response.content_length();
    if content_length.is_some_and(|length| length > limit as u64) {
        return Err(AttemptError::Local(HttpError::ResponseTooLarge { limit }));
    }

    const MAX_INITIAL_BODY_PREALLOC: usize = 1024 * 1024;
    let initial_capacity = content_length
        .and_then(|length| usize::try_from(length).ok())
        .map_or_else(
            || limit.min(8192),
            |length| length.min(limit).min(MAX_INITIAL_BODY_PREALLOC),
        );
    let mut body = BytesMut::with_capacity(initial_capacity);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| AttemptError::Transport(map_reqwest_error(&error)))?
    {
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Err(AttemptError::Local(HttpError::ResponseTooLarge { limit }));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(HttpResponse::new(status, headers, body.freeze(), attempts))
}

/// 使用 `reqwest` 稳定分类接口映射脱敏传输错误细类，不读取底层错误文本。
fn map_reqwest_error(error: &ReqwestError) -> HttpTransportErrorKind {
    if error.is_timeout() {
        HttpTransportErrorKind::Timeout
    } else if error.is_connect() {
        HttpTransportErrorKind::Connection
    } else if error.is_request() {
        HttpTransportErrorKind::Protocol
    } else {
        HttpTransportErrorKind::Other
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use reqwest::Client as ReqwestClient;
    use tokio::{io::AsyncWriteExt, net::TcpListener, spawn, time as tokio_time};

    use super::map_reqwest_error;
    use crate::error::HttpTransportErrorKind;

    #[tokio::test(flavor = "current_thread")]
    async fn map_reqwest_error_classifies_timeout_connect_protocol_and_other() {
        let timeout_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let timeout_addr = timeout_listener.local_addr().unwrap();
        let accept_task = spawn(async move {
            let (_stream, _) = timeout_listener.accept().await.unwrap();
            tokio_time::sleep(Duration::from_millis(200)).await;
        });
        let timeout_client = ReqwestClient::builder()
            .timeout(Duration::from_millis(25))
            .build()
            .unwrap();
        let timeout_err = timeout_client
            .get(format!("http://{timeout_addr}/slow"))
            .send()
            .await
            .unwrap_err();
        assert_eq!(
            map_reqwest_error(&timeout_err),
            HttpTransportErrorKind::Timeout
        );
        accept_task.abort();
        let _ = accept_task.await;

        let unused_port = {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            listener.local_addr().unwrap().port()
        };
        let connect_err = ReqwestClient::new()
            .get(format!("http://127.0.0.1:{unused_port}/closed"))
            .send()
            .await
            .unwrap_err();
        assert_eq!(
            map_reqwest_error(&connect_err),
            HttpTransportErrorKind::Connection
        );

        let proto_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proto_addr = proto_listener.local_addr().unwrap();
        let proto_task = spawn(async move {
            let (mut stream, _) = proto_listener.accept().await.unwrap();
            let _ = stream.write_all(b"NOT_AN_HTTP_RESPONSE\r\n\r\n").await;
        });
        let proto_err = ReqwestClient::new()
            .get(format!("http://{proto_addr}/bad-proto"))
            .send()
            .await
            .unwrap_err();
        assert_eq!(
            map_reqwest_error(&proto_err),
            HttpTransportErrorKind::Protocol
        );
        let _ = proto_task.await;

        let builder_err = ReqwestClient::new()
            .get("http://[invalid-host")
            .send()
            .await
            .unwrap_err();
        assert_eq!(
            map_reqwest_error(&builder_err),
            HttpTransportErrorKind::Other
        );
    }
}
