//! 基于 `ureq` 的同步阻塞 HTTP 客户端（[`HttpClient`]）与链式请求构造器（[`SyncRequestBuilder`]）。
//!
//! 本模块仅在启用 `sync` feature 时编译，不依赖 `reqwest`；当同时启用 `async` feature 时，
//! 仍会拦截在 Tokio 运行时线程内的误用阻塞调用并返回 [`HttpError::BlockingInAsyncRuntime`]。

use std::{
    fmt,
    io::{Error, ErrorKind, Read},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use bytes::Bytes;
#[cfg(feature = "json")]
use serde::Serialize;
#[cfg(feature = "async")]
use tokio::runtime::Handle;
use ureq::{
    Agent as SyncAgent, Body as SyncBody, Error as SyncError, RequestExt,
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
    coalesce::{DispatchRole, FlightOutcome, ShardedCoalesceState, SyncFlight, SyncLeaderGuard},
    config::HttpConfig,
    deduplication::DeduplicationPolicy,
    error::{HttpError, HttpTransportErrorKind},
    headers::HttpHeaders,
    method::HttpMethod,
    options::HttpRequestOptions,
    planner::{AttemptAndCoalescePlanner, FollowerCancelDecision, RetryDecision},
    prepared::{self, AttemptError, HopRequest, PreparedRequest},
    request::{HttpRequest, RequestDraft},
    response::HttpResponse,
    retry::RetryPolicy,
    telemetry,
};

/// [`HttpClient`] 内部通过 `Arc` 共享的不可变客户端状态。
struct SyncClientInner {
    /// 客户端配置。
    config: HttpConfig,
    /// `ureq` 连接池与传输代理。
    agent: SyncAgent,
    /// 16 分片锁同步 single-flight 与有界完成缓存。
    coalesce: ShardedCoalesceState<SyncFlight>,
}

/// 可低成本 [`Clone`] 共享的同步受限 HTTP 客户端。
///
/// 默认关闭系统代理、自动重定向、隐式重试与自动解压，并支持自定义根 CA 证书、受控跨源
/// 敏感头剥离、64 字节位图重试策略（带 Jitter）以及 16 分片 single-flight 合并。
///
/// # Examples
///
/// ```
/// use axutils_http::{HttpClient, HttpConfig};
///
/// let client = HttpClient::new(HttpConfig::default()).unwrap();
/// let cloned = client.clone();
/// assert_eq!(cloned.config().request_timeout().as_secs(), 30);
/// ```
#[derive(Clone)]
pub struct HttpClient {
    /// 共享内部客户端状态。
    inner: Arc<SyncClientInner>,
}

impl HttpClient {
    /// 按指定 [`HttpConfig`] 构造同步 HTTP 客户端（不发起网络连接）。
    ///
    /// # Errors
    ///
    /// 自定义根 CA PEM 无法被 `rustls`/`ureq` 解析时返回 [`HttpError::ClientBuild`]。
    pub fn new(config: HttpConfig) -> Result<Self, HttpError> {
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

        let agent = builder.build().new_agent();
        Ok(Self {
            inner: Arc::new(SyncClientInner {
                config,
                agent,
                coalesce: ShardedCoalesceState::new(),
            }),
        })
    }

    /// 返回当前客户端绑定的不可变配置引用。
    #[must_use]
    pub fn config(&self) -> &HttpConfig {
        &self.inner.config
    }

    /// 开始构造一条指定方法与目标 URL 的同步链式请求。
    #[must_use]
    pub fn request(&self, method: HttpMethod, url: impl AsRef<str>) -> SyncRequestBuilder<'_> {
        SyncRequestBuilder {
            client: self,
            draft: RequestDraft::new(method, url.as_ref()),
        }
    }

    /// 开始构造一条同步 `GET` 链式请求。
    #[must_use]
    pub fn get(&self, url: impl AsRef<str>) -> SyncRequestBuilder<'_> {
        self.request(HttpMethod::Get, url)
    }

    /// 开始构造一条同步 `POST` 链式请求。
    #[must_use]
    pub fn post(&self, url: impl AsRef<str>) -> SyncRequestBuilder<'_> {
        self.request(HttpMethod::Post, url)
    }

    /// 开始构造一条同步 `PUT` 链式请求。
    #[must_use]
    pub fn put(&self, url: impl AsRef<str>) -> SyncRequestBuilder<'_> {
        self.request(HttpMethod::Put, url)
    }

    /// 开始构造一条同步 `PATCH` 链式请求。
    #[must_use]
    pub fn patch(&self, url: impl AsRef<str>) -> SyncRequestBuilder<'_> {
        self.request(HttpMethod::Patch, url)
    }

    /// 开始构造一条同步 `DELETE` 链式请求。
    #[must_use]
    pub fn delete(&self, url: impl AsRef<str>) -> SyncRequestBuilder<'_> {
        self.request(HttpMethod::Delete, url)
    }

    /// 开始构造一条同步 `HEAD` 链式请求。
    #[must_use]
    pub fn head(&self, url: impl AsRef<str>) -> SyncRequestBuilder<'_> {
        self.request(HttpMethod::Head, url)
    }

    /// 同步执行已构造的 [`HttpRequest`]，返回受响应体预算限制的 [`HttpResponse`]。
    ///
    /// # Errors
    ///
    /// 在同时启用 `async` feature 且当前线程位于 Tokio 运行时内时返回
    /// [`HttpError::BlockingInAsyncRuntime`]；其余本地校验、网络传输、超时或单飞错误按
    /// [`HttpError`] 对应变体返回。
    pub fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let started = telemetry::start_timer();
        let result = self.execute_inner(request);
        telemetry::record_completion("sync", &result, started);
        result
    }

    /// 同步执行核心流程：本地准备、16 分片角色分配、Leader 取消接棒恢复与网络执行。
    fn execute_inner(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        #[cfg(feature = "async")]
        if Handle::try_current().is_ok() {
            return Err(HttpError::BlockingInAsyncRuntime);
        }

        let prepared = PreparedRequest::prepare(&self.inner.config, request)?;
        let deadline = Instant::now() + prepared.timeout;
        let mut planner =
            AttemptAndCoalescePlanner::new(deadline, prepared.retry_policy, &prepared.method);

        let Some(key) = self.inner.coalesce.make_key(&prepared) else {
            telemetry::record_dispatch("sync", &prepared.method, "direct");
            return self.execute_network(&prepared, &mut planner);
        };

        loop {
            let role = self.inner.coalesce.select_role(
                &key,
                prepared.deduplication_policy,
                SyncFlight::new,
            );
            match role {
                DispatchRole::Cached(response) => {
                    telemetry::record_dispatch("sync", &prepared.method, "cache_hit");
                    return Ok(response);
                }
                DispatchRole::Bypass => {
                    telemetry::record_dispatch("sync", &prepared.method, "capacity_bypass");
                    return self.execute_network(&prepared, &mut planner);
                }
                DispatchRole::Follower(flight) => {
                    telemetry::record_dispatch("sync", &prepared.method, "follower");
                    match flight.wait(planner.deadline())? {
                        FlightOutcome::Completed(result) => return result,
                        FlightOutcome::Cancelled => {
                            match planner.on_leader_cancelled(Instant::now()) {
                                FollowerCancelDecision::RetryDispatch => {
                                    telemetry::record_dispatch(
                                        "sync",
                                        &prepared.method,
                                        "leader_recovered",
                                    );
                                    continue;
                                }
                                FollowerCancelDecision::Fail(error) => return Err(error),
                            }
                        }
                    }
                }
                DispatchRole::Leader(flight) => {
                    let guard = SyncLeaderGuard::new(&self.inner.coalesce, key, flight, prepared);
                    telemetry::record_dispatch("sync", &guard.prepared.method, "leader");
                    let result = self.execute_network(&guard.prepared, &mut planner);
                    return guard.finish(result);
                }
            }
        }
    }

    /// 在单一总 deadline 内执行受控重定向与带 Jitter 退避的同步网络尝试。
    ///
    /// 外层每次重试尝试仅递增 1 次 `planner.attempts`；单次尝试内的受控重定向跳步在同一尝试配额与
    /// 同一总 deadline 内完成，若需进入下一次重试则从初始跳与 `redirects_followed = 0` 重新发起。
    fn execute_network(
        &self,
        prepared: &PreparedRequest,
        planner: &mut AttemptAndCoalescePlanner,
    ) -> Result<HttpResponse, HttpError> {
        loop {
            let (attempts, initial_remaining) = planner.begin_attempt(Instant::now())?;
            let response = match self.execute_sync_attempt_with_redirects(
                prepared,
                planner,
                initial_remaining,
            ) {
                Ok(response) => response,
                Err(AttemptError::Local(error)) => return Err(error),
                Err(AttemptError::Transport(kind)) => {
                    self.handle_transport_retry(planner, kind)?;
                    continue;
                }
            };

            let status = response.status().as_u16();
            // 命中可重试临时状态码时释放响应并按状态机退避，下一轮从初始跳重新发起。
            match planner.on_response_status(status, Instant::now()) {
                RetryDecision::Accept => {}
                RetryDecision::Sleep {
                    retry_number,
                    attempts,
                    delay,
                } => {
                    drop(response);
                    self.sleep_for_retry(planner, retry_number, attempts, delay)?;
                    continue;
                }
                RetryDecision::TimeoutBeforeSleep {
                    retry_number,
                    attempts,
                    delay,
                    error,
                } => {
                    drop(response);
                    telemetry::record_retry("sync", retry_number, attempts, delay, "timeout");
                    return Err(error);
                }
                RetryDecision::Fail(error) => {
                    drop(response);
                    return Err(error);
                }
            }

            // 读取有界响应体；本地限额失败直接返回，正文传输中断按策略决定是否重试。
            match read_sync_response(
                response,
                self.inner.config.max_response_body_bytes(),
                attempts,
            ) {
                Ok(resp) => return Ok(resp),
                Err(AttemptError::Local(error)) => return Err(error),
                Err(AttemptError::Transport(kind)) => {
                    self.handle_transport_retry(planner, kind)?;
                }
            }
        }
    }

    /// 在单次尝试内完成受控重定向跳步循环，每跳均受同一总 `deadline` 严格约束。
    fn execute_sync_attempt_with_redirects(
        &self,
        prepared: &PreparedRequest,
        planner: &AttemptAndCoalescePlanner,
        initial_remaining: Duration,
    ) -> Result<SyncResponse<SyncBody>, AttemptError> {
        let max_redirects = self.inner.config.max_redirects();
        let mut current_hop = prepared.initial_hop();
        let mut redirects_followed = 0usize;
        let mut hop_remaining = initial_remaining;

        loop {
            let response = self.run_sync_attempt(&current_hop, hop_remaining)?;
            let status = response.status().as_u16();
            let location = response
                .headers()
                .get("location")
                .map(|value| value.as_bytes().to_vec());

            // 优先判定受控重定向：未启用重定向时直接返回 Ok(None)。
            if let Some(next_hop) = prepared::resolve_redirect_hop(
                &current_hop,
                status,
                location.as_deref(),
                redirects_followed,
                max_redirects,
            )
            .map_err(AttemptError::Local)?
            {
                drop(response);
                current_hop = next_hop;
                redirects_followed += 1;
                hop_remaining = planner.remaining(Instant::now());
                if hop_remaining.is_zero() {
                    return Err(AttemptError::Transport(HttpTransportErrorKind::Timeout));
                }
                continue;
            }

            return Ok(response);
        }
    }

    /// 按状态机决策处理传输层失败：若允许重试则退避睡眠，否则返回最终错误。
    fn handle_transport_retry(
        &self,
        planner: &mut AttemptAndCoalescePlanner,
        kind: HttpTransportErrorKind,
    ) -> Result<(), HttpError> {
        match planner.on_transport_error(kind, Instant::now()) {
            RetryDecision::Sleep {
                retry_number,
                attempts,
                delay,
            } => self.sleep_for_retry(planner, retry_number, attempts, delay),
            RetryDecision::TimeoutBeforeSleep {
                retry_number,
                attempts,
                delay,
                error,
            } => {
                telemetry::record_retry("sync", retry_number, attempts, delay, "timeout");
                Err(error)
            }
            RetryDecision::Fail(error) => Err(error),
            RetryDecision::Accept => Ok(()),
        }
    }

    /// 执行同步阻塞退避并在唤醒后复核总 deadline。
    fn sleep_for_retry(
        &self,
        planner: &AttemptAndCoalescePlanner,
        retry_number: u32,
        attempts: u32,
        delay: Duration,
    ) -> Result<(), HttpError> {
        thread::sleep(delay);
        if let Err(error) = planner.check_after_sleep(Instant::now()) {
            telemetry::record_retry("sync", retry_number, attempts, delay, "timeout");
            return Err(error);
        }
        telemetry::record_retry("sync", retry_number, attempts, delay, "scheduled");
        Ok(())
    }

    /// 发起单次 `ureq` 网络请求，单次超时严格受限于总预算剩余值。
    fn run_sync_attempt(
        &self,
        hop: &HopRequest,
        remaining: Duration,
    ) -> Result<SyncResponse<SyncBody>, AttemptError> {
        let connect_timeout = remaining.min(self.inner.config.connect_timeout());
        if let Some(body) = &hop.body {
            let request =
                build_ureq_request(&hop.method, hop.url.as_str(), &hop.headers, body.as_ref())?;
            request
                .with_agent(&self.inner.agent)
                .configure()
                .timeout_global(Some(remaining))
                .timeout_connect(Some(connect_timeout))
                .run()
                .map_err(|error| AttemptError::Transport(map_ureq_error(&error)))
        } else {
            let request = build_ureq_request(&hop.method, hop.url.as_str(), &hop.headers, ())?;
            request
                .with_agent(&self.inner.agent)
                .configure()
                .timeout_global(Some(remaining))
                .timeout_connect(Some(connect_timeout))
                .run()
                .map_err(|error| AttemptError::Transport(map_ureq_error(&error)))
        }
    }
}

impl fmt::Debug for HttpClient {
    /// 仅委托脱敏后的配置展示，不暴露底层连接池或请求状态。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpClient")
            .field("config", &self.inner.config)
            .finish()
    }
}

/// 同步 [`HttpClient`] 专用的链式请求构造器。
///
/// 所有配置方法均支持无缝链式调用，并在最终 [`Self::send`] 或 [`Self::build`] 时返回首个错误。
#[derive(Debug)]
pub struct SyncRequestBuilder<'a> {
    /// 借用的同步客户端实例。
    client: &'a HttpClient,
    /// 共享链式请求草稿。
    draft: RequestDraft,
}

impl SyncRequestBuilder<'_> {
    /// 设置单条请求头（替换同名旧项）。
    #[must_use]
    pub fn header(mut self, name: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> Self {
        self.draft.header(name, value);
        self
    }

    /// 追加单条请求头（非敏感头保留重复顺序）。
    #[must_use]
    pub fn append_header(mut self, name: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> Self {
        self.draft.append_header(name, value);
        self
    }

    /// 批量追加请求头集合。
    #[must_use]
    pub fn headers(mut self, headers: HttpHeaders) -> Self {
        self.draft.headers(headers);
        self
    }

    /// 设置零拷贝原始请求体（支持 `Bytes`、`Vec<u8>`、`&'static [u8]`、`String` 等）。
    #[must_use]
    pub fn body(mut self, body: impl Into<Bytes>) -> Self {
        self.draft.body(body);
        self
    }

    /// 序列化并追加 URL 查询参数（需要启用 `json` feature）。
    #[cfg(feature = "json")]
    #[cfg_attr(docsrs, doc(cfg(feature = "json")))]
    #[must_use]
    pub fn query<Q: Serialize + ?Sized>(mut self, query: &Q) -> Self {
        self.draft.query(query);
        self
    }

    /// 序列化 JSON 请求体并在缺失时补充 `Content-Type: application/json`（需要启用 `json` feature）。
    #[cfg(feature = "json")]
    #[cfg_attr(docsrs, doc(cfg(feature = "json")))]
    #[must_use]
    pub fn json<B: Serialize + ?Sized>(mut self, body: &B) -> Self {
        self.draft.json(body);
        self
    }

    /// 序列化 URL 编码表单并在缺失时补充 `Content-Type: application/x-www-form-urlencoded`（需要启用 `json` feature）。
    #[cfg(feature = "json")]
    #[cfg_attr(docsrs, doc(cfg(feature = "json")))]
    #[must_use]
    pub fn form<F: Serialize + ?Sized>(mut self, form: &F) -> Self {
        self.draft.form(form);
        self
    }

    /// 覆盖本次请求总时间预算。
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.draft.timeout(timeout);
        self
    }

    /// 覆盖本次请求重试策略。
    #[must_use]
    pub fn retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.draft.retry_policy(policy);
        self
    }

    /// 覆盖本次请求合并与完成缓存策略。
    #[must_use]
    pub fn deduplication_policy(mut self, policy: DeduplicationPolicy) -> Self {
        self.draft.deduplication_policy(policy);
        self
    }

    /// 批量应用 [`HttpRequestOptions`]。
    #[must_use]
    pub fn options(mut self, options: HttpRequestOptions) -> Self {
        self.draft.options(options);
        self
    }

    /// 仅构造并返回 [`HttpRequest`]，不立即发送。
    ///
    /// # Errors
    ///
    /// 链式配置中出现任意校验或序列化失败时返回首个 [`HttpError`]。
    pub fn build(self) -> Result<HttpRequest, HttpError> {
        self.draft.build()
    }

    /// 构造并同步发送请求。
    ///
    /// # Errors
    ///
    /// 请求校验、序列化、网络传输或预算超限时返回脱敏 [`HttpError`]。
    pub fn send(self) -> Result<HttpResponse, HttpError> {
        match self.draft.build() {
            Ok(request) => self.client.execute(request),
            Err(error) => {
                let result = Err(error);
                telemetry::record_completion("sync", &result, None);
                result
            }
        }
    }
}

/// 将内部跳步请求转换为 `ureq::http::Request`，所有底层解析错误均脱敏收敛。
fn build_ureq_request<S: ureq::AsSendBody>(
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
fn read_sync_response(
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
