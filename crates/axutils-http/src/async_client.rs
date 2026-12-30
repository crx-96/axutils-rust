//! 基于 `reqwest` 与 `tokio` 的异步 HTTP 客户端（[`AsyncHttpClient`]）与链式请求构造器
//! （[`AsyncRequestBuilder`]）。
//!
//! 本模块仅在启用 `async` feature 时编译，**完全不依赖 `ureq`**；所有异步方法均不带冗余
//! `_async` 后缀，显式关闭自动解压、系统代理、自动重定向与底层隐式重试。

mod builder;
mod transport;

use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

use reqwest::{Client as ReqwestClient, Response as ReqwestResponse};
use tokio::{runtime::Handle, time as tokio_time};

use crate::{
    coalesce::{AsyncFlight, AsyncLeaderGuard, DispatchRole, FlightOutcome, ShardedCoalesceState},
    config::HttpConfig,
    error::{HttpError, HttpTransportErrorKind},
    method::HttpMethod,
    planner::{AttemptAndCoalescePlanner, FollowerCancelDecision, RetryDecision},
    prepared::{self, AttemptError, PreparedRequest},
    request::HttpRequest,
    response::HttpResponse,
    telemetry,
};

pub use builder::AsyncRequestBuilder;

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
        let client = transport::build_reqwest_client(&config)?;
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
        AsyncRequestBuilder::new(self, method, url.as_ref())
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

            match transport::read_async_response(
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
    ) -> Result<ReqwestResponse, AttemptError> {
        let max_redirects = self.inner.config.max_redirects();
        let mut current_hop = prepared.initial_hop();
        let mut redirects_followed = 0usize;
        let mut hop_remaining = initial_remaining;

        loop {
            let response =
                transport::run_async_attempt(&self.inner.client, &current_hop, hop_remaining)
                    .await?;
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
