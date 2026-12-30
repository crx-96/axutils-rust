//! `ureq` 同步底层传输适配：代理构造、请求转换、有界响应读取与脱敏错误分类。

use std::{
    io::{Error, ErrorKind, Read},
    time::Duration,
};

use bytes::Bytes;
use ureq::{
    Agent as SyncAgent, AsSendBody, Body as SyncBody, Error as SyncError, RequestExt,
    http::{
        HeaderName as SyncHeaderName, HeaderValue as SyncHeaderValue, Method as SyncMethod,
        Request as SyncRequest, Response as SyncResponse,
    },
    tls::{
        Certificate as UreqCertificate, RootCerts as UreqRootCerts, TlsConfig as UreqTlsConfig,
        TlsProvider as UreqTlsProvider,
    },
};

use crate::{
    config::HttpConfig,
    error::{HttpError, HttpTransportErrorKind},
    headers::HttpHeaders,
    method::HttpMethod,
    prepared::{AttemptError, HopRequest},
    response::HttpResponse,
};

/// 按不可变 [`HttpConfig`] 构造关闭代理、重定向与自动解压的 `ureq` 同步代理。
pub(super) fn build_sync_agent(config: &HttpConfig) -> Result<SyncAgent, HttpError> {
    let mut builder = SyncAgent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .max_redirects(0)
        .allow_non_standard_methods(true)
        .max_idle_connections_per_host(config.max_idle_connections_per_host())
        .max_idle_connections(config.max_idle_connections_per_host().saturating_mul(4))
        .max_idle_age(config.idle_connection_timeout())
        .timeout_global(Some(config.request_timeout()))
        .timeout_connect(Some(config.connect_timeout()))
        .accept_encoding("")
        .user_agent("");

    if !config.custom_root_cas().is_empty() {
        let mut certs = Vec::with_capacity(config.custom_root_cas().len());
        for pem in config.custom_root_cas() {
            let cert = UreqCertificate::from_pem(pem).map_err(|_| HttpError::ClientBuild)?;
            certs.push(cert);
        }
        let roots = UreqRootCerts::new_with_certs(&certs);
        builder = builder.tls_config(
            UreqTlsConfig::builder()
                .provider(UreqTlsProvider::Rustls)
                .root_certs(roots)
                .build(),
        );
    }

    Ok(builder.build().new_agent())
}

/// 发起单次 `ureq` 网络请求，单次超时严格受限于总预算剩余值。
pub(super) fn run_sync_attempt(
    agent: &SyncAgent,
    config: &HttpConfig,
    hop: &HopRequest,
    remaining: Duration,
) -> Result<SyncResponse<SyncBody>, AttemptError> {
    let connect_timeout = remaining.min(config.connect_timeout());
    if let Some(body) = &hop.body {
        let request =
            build_ureq_request(&hop.method, hop.url.as_str(), &hop.headers, body.as_ref())?;
        request
            .with_agent(agent)
            .configure()
            .timeout_global(Some(remaining))
            .timeout_connect(Some(connect_timeout))
            .run()
            .map_err(|error| AttemptError::Transport(map_ureq_error(&error)))
    } else {
        let request = build_ureq_request(&hop.method, hop.url.as_str(), &hop.headers, ())?;
        request
            .with_agent(agent)
            .configure()
            .timeout_global(Some(remaining))
            .timeout_connect(Some(connect_timeout))
            .run()
            .map_err(|error| AttemptError::Transport(map_ureq_error(&error)))
    }
}

/// 将内部跳步请求转换为 `ureq::http::Request`，所有底层解析错误均脱敏收敛。
fn build_ureq_request<S: AsSendBody>(
    method: &HttpMethod,
    url: &str,
    headers: &HttpHeaders,
    body: S,
) -> Result<SyncRequest<S>, AttemptError> {
    let method = SyncMethod::from_bytes(method.as_str().as_bytes())
        .map_err(|_| AttemptError::Local(HttpError::InvalidRequest { field: "method" }))?;
    let mut builder = SyncRequest::builder().method(method).uri(url);
    for entry in headers.entries() {
        let name = SyncHeaderName::from_bytes(entry.name.as_bytes())
            .map_err(|_| AttemptError::Local(HttpError::InvalidHeaderName))?;
        let value = SyncHeaderValue::from_bytes(&entry.value)
            .map_err(|_| AttemptError::Local(HttpError::InvalidHeaderValue))?;
        builder = builder.header(name, value);
    }
    builder
        .body(body)
        .map_err(|_| AttemptError::Local(HttpError::InvalidRequest { field: "request" }))
}

/// 读取受 Header 与响应体预算严格限制的同步响应，并以 [`Bytes`] 封装返回。
pub(super) fn read_sync_response(
    response: SyncResponse<SyncBody>,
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
    let content_length = response.body().content_length();
    if content_length.is_some_and(|length| length > limit as u64) {
        return Err(AttemptError::Local(HttpError::ResponseTooLarge { limit }));
    }

    let mut reader = response
        .into_body()
        .into_reader()
        .take(limit.saturating_add(1) as u64);
    const MAX_INITIAL_BODY_PREALLOC: usize = 1024 * 1024;
    let initial_capacity = content_length
        .and_then(|length| usize::try_from(length).ok())
        .map_or_else(
            || limit.min(8192),
            |length| length.min(limit).min(MAX_INITIAL_BODY_PREALLOC),
        );
    let mut body = Vec::with_capacity(initial_capacity);
    let mut buffer = [0u8; 8192];
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|error| AttemptError::Transport(map_sync_body_error(&error)))?;
        if read == 0 {
            break;
        }
        if read > limit.saturating_sub(body.len()) {
            return Err(AttemptError::Local(HttpError::ResponseTooLarge { limit }));
        }
        body.extend_from_slice(&buffer[..read]);
    }
    Ok(HttpResponse::new(
        status,
        headers,
        Bytes::from(body),
        attempts,
    ))
}

/// 将 `ureq` 错误稳定归类为脱敏 [`HttpTransportErrorKind`]。
fn map_ureq_error(error: &SyncError) -> HttpTransportErrorKind {
    match error {
        SyncError::Timeout(_) => HttpTransportErrorKind::Timeout,
        SyncError::Tls(_) | SyncError::Rustls(_) => HttpTransportErrorKind::Tls,
        SyncError::Protocol(_) => HttpTransportErrorKind::Protocol,
        SyncError::Io(io_err) if io_err.kind() == ErrorKind::InvalidData => {
            HttpTransportErrorKind::Tls
        }
        SyncError::Io(_)
        | SyncError::HostNotFound
        | SyncError::ConnectionFailed
        | SyncError::ConnectProxyFailed(_) => HttpTransportErrorKind::Connection,
        _ => HttpTransportErrorKind::Other,
    }
}

/// 分类同步正文读取阶段遇到的 I/O 或内嵌 `ureq` 错误。
fn map_sync_body_error(error: &Error) -> HttpTransportErrorKind {
    if let Some(inner) = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<SyncError>())
    {
        return map_ureq_error(inner);
    }
    match error.kind() {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => HttpTransportErrorKind::Timeout,
        ErrorKind::UnexpectedEof
        | ErrorKind::ConnectionAborted
        | ErrorKind::ConnectionRefused
        | ErrorKind::ConnectionReset
        | ErrorKind::BrokenPipe
        | ErrorKind::NotConnected => HttpTransportErrorKind::Connection,
        _ => HttpTransportErrorKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind};

    use ureq::{Error as SyncError, Timeout};

    use super::map_sync_body_error;
    use crate::error::HttpTransportErrorKind;

    #[test]
    fn sync_body_error_mapper_classifies_io_and_wrapped_ureq_errors() {
        assert_eq!(
            map_sync_body_error(&Error::from(ErrorKind::TimedOut)),
            HttpTransportErrorKind::Timeout
        );
        assert_eq!(
            map_sync_body_error(&Error::from(ErrorKind::ConnectionReset)),
            HttpTransportErrorKind::Connection
        );
        assert_eq!(
            map_sync_body_error(&Error::from(ErrorKind::InvalidData)),
            HttpTransportErrorKind::Other
        );
        assert_eq!(
            map_sync_body_error(&SyncError::Timeout(Timeout::RecvBody).into_io()),
            HttpTransportErrorKind::Timeout
        );
        assert_eq!(
            map_sync_body_error(&Error::new(
                ErrorKind::UnexpectedEof,
                SyncError::Tls("redacted")
            )),
            HttpTransportErrorKind::Tls
        );
    }
}
