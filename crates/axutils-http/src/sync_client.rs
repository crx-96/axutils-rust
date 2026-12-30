//! 基于 `ureq` 的同步阻塞 HTTP 客户端（[`HttpClient`]）与链式请求构造器（[`SyncRequestBuilder`]）。
//!
//! 本模块仅在启用 `sync` feature 时编译，不依赖 `reqwest`；当同时启用 `async` feature 时，
//! 仍会拦截在 Tokio 运行时线程内的误用阻塞调用并返回 [`HttpError::BlockingInAsyncRuntime`]。

mod builder;
mod transport;

use std::{
    fmt,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

#[cfg(feature = "async")]
use tokio::runtime::Handle;
use ureq::{Agent as SyncAgent, Body as SyncBody, http::Response as SyncResponse};

use crate::{
    coalesce::{DispatchRole, FlightOutcome, ShardedCoalesceState, SyncFlight, SyncLeaderGuard},
    config::HttpConfig,
    error::{HttpError, HttpTransportErrorKind},
    method::HttpMethod,
    planner::{AttemptAndCoalescePlanner, FollowerCancelDecision, RetryDecision},
    prepared::{self, AttemptError, PreparedRequest},
    request::HttpRequest,
    response::HttpResponse,
    telemetry,
};

pub use builder::SyncRequestBuilder;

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
        let agent = transport::build_sync_agent(&config)?;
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
        SyncRequestBuilder::new(self, method, url.as_ref())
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
            match transport::read_sync_response(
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
            let response = transport::run_sync_attempt(
                &self.inner.agent,
                &self.inner.config,
                &current_hop,
                hop_remaining,
            )?;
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
