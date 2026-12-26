//! 基于 `reqwest` 与 `tokio` 的异步 HTTP 客户端（[`AsyncHttpClient`]）与链式请求构造器
//! （[`AsyncRequestBuilder`]）。
//!
//! 本模块仅在启用 `async` feature 时编译，**完全不依赖 `ureq`**；所有异步方法均不带冗余
//! `_async` 后缀，显式关闭自动解压、系统代理、自动重定向与底层隐式重试。

use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

use bytes::{Bytes, BytesMut};
use reqwest::{
    Certificate as ReqwestCertificate, Client as ReqwestClient, Method as AsyncMethod,
    header::{HeaderName, HeaderValue},
    redirect::Policy as RedirectPolicy,
    retry as reqwest_retry,
};
#[cfg(feature = "json")]
use serde::Serialize;
use tokio::{runtime::Handle, time as tokio_time};

use crate::{
    coalesce::{AsyncFlight, AsyncLeaderGuard, DispatchRole, FlightOutcome, ShardedCoalesceState},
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

/// [`AsyncHttpClient`] 内部通过 `Arc` 共享的不可变客户端状态。
struct AsyncClientInner {
    /// 客户端不可变配置。
    config: HttpConfig,
    /// `reqwest` 异步客户端与连接池。
    client: ReqwestClient,
    /// 16 分片锁异步 single-flight 与有界完成缓存。
    coalesce: ShardedCoalesceState<AsyncFlight>,
}

/// 可低成本 [`Clone`] 共享的异步受限 HTTP 客户端（零 `ureq` 依赖）。
///
/// 显式关闭 gzip/brotli/deflate/zstd 自动解压、系统代理、自动重定向与底层重试；支持自定义
/// 根 CA 证书、受控跨源重定向敏感头剥离、带 Jitter 的指数退避重试以及 16 分片单飞合并
/// （含 Leader 取消后 Follower 优雅接棒恢复）。
///
/// # Examples
///
/// ```
/// use axutils_http::{AsyncHttpClient, HttpConfig};
///
/// let client = AsyncHttpClient::new(HttpConfig::default()).unwrap();
/// let cloned = client.clone();
/// assert_eq!(cloned.config().connect_timeout().as_secs(), 10);
/// ```
#[derive(Clone)]
pub struct AsyncHttpClient {
    /// 共享内部异步客户端状态。
    inner: Arc<AsyncClientInner>,
}

impl AsyncHttpClient {
    /// 按指定 [`HttpConfig`] 构造异步 HTTP 客户端（不发起网络连接，不要求在 Tokio 运行时内调用）。
    ///
    /// # Errors
    ///
    /// 自定义根 CA PEM 无法解析或底层 TLS/客户端构造失败时返回 [`HttpError::ClientBuild`]。
    pub fn new(config: HttpConfig) -> Result<Self, HttpError> {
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

        let client = builder.build().map_err(|_| HttpError::ClientBuild)?;
        Ok(Self {
            inner: Arc::new(AsyncClientInner {
                config,
                client,
                coalesce: ShardedCoalesceState::new(),
            }),
        })
    }

    /// 返回当前异步客户端绑定的不可变配置引用。
    #[must_use]
    pub fn config(&self) -> &HttpConfig {
        &self.inner.config
    }

    /// 开始构造一条指定方法与目标 URL 的异步链式请求。
    #[must_use]
    pub fn request(&self, method: HttpMethod, url: impl AsRef<str>) -> AsyncRequestBuilder<'_> {
        AsyncRequestBuilder {
            client: self,
            draft: RequestDraft::new(method, url.as_ref()),
        }
    }

    /// 开始构造一条异步 `GET` 链式请求。
    #[must_use]
    pub fn get(&self, url: impl AsRef<str>) -> AsyncRequestBuilder<'_> {
        self.request(HttpMethod::Get, url)
    }

    /// 开始构造一条异步 `POST` 链式请求。
    #[must_use]
    pub fn post(&self, url: impl AsRef<str>) -> AsyncRequestBuilder<'_> {
        self.request(HttpMethod::Post, url)
    }

    /// 开始构造一条异步 `PUT` 链式请求。
    #[must_use]
    pub fn put(&self, url: impl AsRef<str>) -> AsyncRequestBuilder<'_> {
        self.request(HttpMethod::Put, url)
    }

    /// 开始构造一条异步 `PATCH` 链式请求。
    #[must_use]
    pub fn patch(&self, url: impl AsRef<str>) -> AsyncRequestBuilder<'_> {
        self.request(HttpMethod::Patch, url)
    }

    /// 开始构造一条异步 `DELETE` 链式请求。
    #[must_use]
    pub fn delete(&self, url: impl AsRef<str>) -> AsyncRequestBuilder<'_> {
        self.request(HttpMethod::Delete, url)
    }

    /// 开始构造一条异步 `HEAD` 链式请求。
    #[must_use]
    pub fn head(&self, url: impl AsRef<str>) -> AsyncRequestBuilder<'_> {
        self.request(HttpMethod::Head, url)
    }

    /// 异步执行已构造的 [`HttpRequest`]，返回受响应体预算限制的 [`HttpResponse`]。
    ///
    /// # Errors
    ///
    /// 不在活跃 Tokio 运行时上下文中调用返回 [`HttpError::RuntimeRequired`]；其余校验、
    /// 网络传输、超时或单飞恢复失败按 [`HttpError`] 对应变体返回。
    pub async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let started = telemetry::start_timer();
        let result = self.execute_inner(request).await;
        telemetry::record_completion("async", &result, started);
        result
    }

    /// 异步执行核心流程：检查运行时、16 分片角色分配、Leader 取消接棒恢复与网络执行。
    async fn execute_inner(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        if Handle::try_current().is_err() {
            return Err(HttpError::RuntimeRequired);
        }

        let prepared = PreparedRequest::prepare(&self.inner.config, request)?;
        let deadline = Instant::now() + prepared.timeout;
        let mut planner =
            AttemptAndCoalescePlanner::new(deadline, prepared.retry_policy, &prepared.method);

        let Some(key) = self.inner.coalesce.make_key(&prepared) else {
            telemetry::record_dispatch("async", &prepared.method, "direct");
            return self.execute_network(&prepared, &mut planner).await;
        };

        loop {
            let role = self.inner.coalesce.select_role(
                &key,
                prepared.deduplication_policy,
                AsyncFlight::new,
            );
            match role {
                DispatchRole::Cached(response) => {
                    telemetry::record_dispatch("async", &prepared.method, "cache_hit");
                    return Ok(response);
                }
                DispatchRole::Bypass => {
                    telemetry::record_dispatch("async", &prepared.method, "capacity_bypass");
                    return self.execute_network(&prepared, &mut planner).await;
                }
                DispatchRole::Follower(flight) => {
                    telemetry::record_dispatch("async", &prepared.method, "follower");
                    match flight.wait(planner.deadline()).await? {
                        FlightOutcome::Completed(result) => return result,
                        FlightOutcome::Cancelled => {
                            match planner.on_leader_cancelled(Instant::now()) {
                                FollowerCancelDecision::RetryDispatch => {
                                    telemetry::record_dispatch(
                                        "async",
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
                    let guard = AsyncLeaderGuard::new(&self.inner.coalesce, key, flight, prepared);
                    telemetry::record_dispatch("async", &guard.prepared.method, "leader");
                    let result = self.execute_network(&guard.prepared, &mut planner).await;
                    return guard.finish(result);
                }
            }
        }
    }

    /// 在单一总 deadline 内执行受控重定向与带 Jitter 退避的异步网络尝试。
    ///
    /// 外层每次重试尝试仅递增 1 次 `planner.attempts`；单次尝试内的受控重定向跳步在同一尝试配额与
    /// 同一总 deadline 内完成，若需进入下一次重试则从初始跳与 `redirects_followed = 0` 重新发起。
    async fn execute_network(
        &self,
        prepared: &PreparedRequest,
        planner: &mut AttemptAndCoalescePlanner,
    ) -> Result<HttpResponse, HttpError> {
        loop {
            let (attempts, initial_remaining) = planner.begin_attempt(Instant::now())?;
            let response = match self
                .execute_async_attempt_with_redirects(prepared, planner, initial_remaining)
                .await
            {
                Ok(response) => response,
                Err(AttemptError::Local(error)) => return Err(error),
                Err(AttemptError::Transport(kind)) => {
                    self.handle_transport_retry(planner, kind).await?;
                    continue;
                }
            };

            let status = response.status().as_u16();
            match planner.on_response_status(status, Instant::now()) {
                RetryDecision::Accept => {}
                RetryDecision::Sleep {
                    retry_number,
                    attempts,
                    delay,
                } => {
                    drop(response);
                    self.sleep_for_retry(planner, retry_number, attempts, delay)
                        .await?;
                    continue;
                }
                RetryDecision::TimeoutBeforeSleep {
                    retry_number,
                    attempts,
                    delay,
                    error,
                } => {
                    drop(response);
                    telemetry::record_retry("async", retry_number, attempts, delay, "timeout");
                    return Err(error);
                }
                RetryDecision::Fail(error) => {
                    drop(response);
                    return Err(error);
                }
            }

            match read_async_response(
                response,
                self.inner.config.max_response_body_bytes(),
                attempts,
            )
            .await
            {
                Ok(resp) => return Ok(resp),
                Err(AttemptError::Local(error)) => return Err(error),
                Err(AttemptError::Transport(kind)) => {
                    self.handle_transport_retry(planner, kind).await?;
                }
            }
        }
    }

    /// 在单次异步尝试内完成受控重定向跳步循环，每跳均受同一总 `deadline` 严格约束。
    async fn execute_async_attempt_with_redirects(
        &self,
        prepared: &PreparedRequest,
        planner: &AttemptAndCoalescePlanner,
        initial_remaining: Duration,
    ) -> Result<reqwest::Response, AttemptError> {
        let max_redirects = self.inner.config.max_redirects();
        let mut current_hop = prepared.initial_hop();
        let mut redirects_followed = 0usize;
        let mut hop_remaining = initial_remaining;

        loop {
            let response = self.run_async_attempt(&current_hop, hop_remaining).await?;
            let status = response.status().as_u16();
            let location = response
                .headers()
                .get("location")
                .map(|value| value.as_bytes().to_vec());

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

    /// 按状态机决策处理异步传输失败。
    async fn handle_transport_retry(
        &self,
        planner: &mut AttemptAndCoalescePlanner,
        kind: HttpTransportErrorKind,
    ) -> Result<(), HttpError> {
        match planner.on_transport_error(kind, Instant::now()) {
            RetryDecision::Sleep {
                retry_number,
                attempts,
                delay,
            } => {
                self.sleep_for_retry(planner, retry_number, attempts, delay)
                    .await
            }
            RetryDecision::TimeoutBeforeSleep {
                retry_number,
                attempts,
                delay,
                error,
            } => {
                telemetry::record_retry("async", retry_number, attempts, delay, "timeout");
                Err(error)
            }
            RetryDecision::Fail(error) => Err(error),
            RetryDecision::Accept => Ok(()),
        }
    }

    /// 执行异步退避睡眠并在醒来后复核总 deadline。
    async fn sleep_for_retry(
        &self,
        planner: &AttemptAndCoalescePlanner,
        retry_number: u32,
        attempts: u32,
        delay: Duration,
    ) -> Result<(), HttpError> {
        tokio_time::sleep(delay).await;
        if let Err(error) = planner.check_after_sleep(Instant::now()) {
            telemetry::record_retry("async", retry_number, attempts, delay, "timeout");
            return Err(error);
        }
        telemetry::record_retry("async", retry_number, attempts, delay, "scheduled");
        Ok(())
    }

    /// 发起单次 `reqwest` 异步网络请求；请求体经 `Bytes::clone()` O(1) 零拷贝移交。
    async fn run_async_attempt(
        &self,
        hop: &HopRequest,
        remaining: Duration,
    ) -> Result<reqwest::Response, AttemptError> {
        let method = AsyncMethod::from_bytes(hop.method.as_str().as_bytes())
            .map_err(|_| AttemptError::Local(HttpError::InvalidRequest { field: "method" }))?;
        let mut builder = self
            .inner
            .client
            .request(method, hop.url.as_str())
            .timeout(remaining);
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
}

impl fmt::Debug for AsyncHttpClient {
    /// 仅委托脱敏后的配置展示。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AsyncHttpClient")
            .field("config", &self.inner.config)
            .finish()
    }
}

/// 异步 [`AsyncHttpClient`] 专用的链式请求构造器。
#[derive(Debug)]
pub struct AsyncRequestBuilder<'a> {
    /// 借用的异步客户端实例。
    client: &'a AsyncHttpClient,
    /// 共享链式请求草稿。
    draft: RequestDraft,
}

impl AsyncRequestBuilder<'_> {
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

    /// 设置零拷贝原始请求体。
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

    /// 构造并异步发送请求。
    ///
    /// # Errors
    ///
    /// 请求校验、序列化、缺失 Tokio 运行时、网络传输或预算超限时返回脱敏 [`HttpError`]。
    pub async fn send(self) -> Result<HttpResponse, HttpError> {
        match self.draft.build() {
            Ok(request) => self.client.execute(request).await,
            Err(error) => {
                let result = Err(error);
                telemetry::record_completion("async", &result, None);
                result
            }
        }
    }
}

/// 按 chunk 流式读取受限异步响应体，并以 [`BytesMut::freeze`] 零拷贝转为 [`Bytes`]。
async fn read_async_response(
    mut response: reqwest::Response,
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
fn map_reqwest_error(error: &reqwest::Error) -> HttpTransportErrorKind {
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

    use tokio::{io::AsyncWriteExt, net::TcpListener, time as tokio_time};

    use super::map_reqwest_error;
    use crate::error::HttpTransportErrorKind;

    #[tokio::test(flavor = "current_thread")]
    async fn map_reqwest_error_classifies_timeout_connect_protocol_and_other() {
        let timeout_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let timeout_addr = timeout_listener.local_addr().unwrap();
        let accept_task = tokio::spawn(async move {
            let (_stream, _) = timeout_listener.accept().await.unwrap();
            tokio_time::sleep(Duration::from_millis(200)).await;
        });
        let timeout_client = reqwest::Client::builder()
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
        let connect_err = reqwest::Client::new()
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
        let proto_task = tokio::spawn(async move {
            let (mut stream, _) = proto_listener.accept().await.unwrap();
            let _ = stream.write_all(b"NOT_AN_HTTP_RESPONSE\r\n\r\n").await;
        });
        let proto_err = reqwest::Client::new()
            .get(format!("http://{proto_addr}/bad-proto"))
            .send()
            .await
            .unwrap_err();
        assert_eq!(
            map_reqwest_error(&proto_err),
            HttpTransportErrorKind::Protocol
        );
        let _ = proto_task.await;

        let builder_err = reqwest::Client::new()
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
