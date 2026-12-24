//! 基于 `reqwest` 的异步 HTTP 执行路径。

use std::time::{Duration, Instant};

use reqwest::{
    Method as AsyncMethod,
    header::{HeaderName, HeaderValue},
};
use tokio::runtime::Handle;
use tokio::time;

#[cfg(feature = "tracing")]
use crate::telemetry::http as http_trace;

use super::coalesce::{AsyncFlight, DispatchRole};
use super::policy::{self, AsyncLeaderGuard};
use super::prepared::{self, AttemptError, PreparedRequest};
use super::retry::RetryPolicy;
use super::{
    HttpClient, HttpError, HttpHeaders, HttpRequest, HttpResponse, HttpTransportErrorKind,
};

impl HttpClient {
    /// 异步执行请求。
    ///
    /// 该方法只在启用 `http-async` feature 时存在，并要求调用方已经运行在
    /// Tokio runtime 中；crate 不创建 runtime，也不会在异步入口中调用 `block_on`。
    pub async fn execute_async(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        // 统一记录已完成调用；取消 future 不会留下虚假的完成事件。
        #[cfg(feature = "tracing")]
        let started = Instant::now();
        let result = self.execute_async_inner(request).await;
        #[cfg(feature = "tracing")]
        http_trace::record_completion("async", &result, started);
        result
    }

    /// 完成本地准备并选择缓存、follower 或独立异步网络执行。
    async fn execute_async_inner(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        // 使用调用方 runtime；缺少 runtime 时在创建等待器或访问网络前返回稳定错误。
        if Handle::try_current().is_err() {
            return Err(HttpError::RuntimeRequired);
        }

        // 重试与 follower 等待共用本次调用 deadline，不为每次重试重置预算。
        let mut prepared = self.prepare(request)?;
        let deadline = Instant::now() + prepared.timeout;
        let Some(key) = self.coalesce_key(&prepared) else {
            #[cfg(feature = "tracing")]
            http_trace::record_dispatch("async", &prepared.method, "direct");
            return self.execute_network_async(&mut prepared, deadline).await;
        };

        // 只在内存角色判定期间持同步锁；仅 Leader 分支分配 AsyncFlight，命中/绕过零额外分配。
        let role = policy::recover_lock(&self.async_state).select_role(
            &key,
            &prepared.deduplication_policy,
            AsyncFlight::new,
        );

        // 离开状态锁后按角色执行；任何网络或 follower 等待均不持有状态锁。
        match role {
            DispatchRole::Bypass => {
                #[cfg(feature = "tracing")]
                http_trace::record_dispatch("async", &prepared.method, "capacity_bypass");
                self.execute_network_async(&mut prepared, deadline).await
            }
            DispatchRole::Cached(response) => {
                #[cfg(feature = "tracing")]
                http_trace::record_dispatch("async", &prepared.method, "cache_hit");
                Ok(response)
            }
            DispatchRole::Follower(flight) => {
                #[cfg(feature = "tracing")]
                http_trace::record_dispatch("async", &prepared.method, "follower");
                flight.wait(deadline).await
            }
            DispatchRole::Leader(flight) => {
                // 在触发可能 panic 的观测回调前先建立 RAII 守卫，确保 panic 或取消均释放在途占位并通知 follower。
                let mut guard = AsyncLeaderGuard::new(self, key, flight, prepared);
                #[cfg(feature = "tracing")]
                http_trace::record_dispatch("async", &guard.prepared.method, "leader");

                let result = self
                    .execute_network_async(&mut guard.prepared, deadline)
                    .await;
                guard.finish(result)
            }
        }
    }

    /// 在单一总 deadline 内执行有限异步尝试，保留网络次数与本地错误的区别。
    async fn execute_network_async(
        &self,
        prepared: &mut PreparedRequest,
        deadline: Instant,
    ) -> Result<HttpResponse, HttpError> {
        let mut retries = 0;
        let mut attempts = 0;
        loop {
            // 每次尝试仅获得尚未消耗的总预算，避免慢请求通过重试无限延长。
            let remaining = policy::remaining_until(deadline);
            if remaining.is_zero() {
                return Err(policy::deadline_error(prepared, attempts));
            }
            attempts += 1;
            let can_retry_after = policy::can_retry(prepared, attempts);
            match self
                .run_async_attempt(prepared, remaining, can_retry_after)
                .await
            {
                Ok(response) => {
                    // 可重试状态直接释放响应并退避，不额外读取即将丢弃的正文。
                    let status = response.status().as_u16();
                    if can_retry_after && prepared.retry_policy.should_retry_status(status) {
                        drop(response);
                        retries += 1;
                        self.wait_for_retry_async(
                            &prepared.retry_policy,
                            retries,
                            deadline,
                            attempts,
                        )
                        .await?;
                        continue;
                    }
                    // 正文读取的本地限额失败立即返回；网络中断仍受方法和次数策略约束。
                    match read_async_response(
                        response,
                        self.config.max_response_body_bytes(),
                        attempts,
                    )
                    .await
                    {
                        Ok(response) => return Ok(response),
                        Err(AttemptError::Local(error)) => return Err(error),
                        Err(AttemptError::Transport(kind)) => {
                            if can_retry_after {
                                retries += 1;
                                self.wait_for_retry_async(
                                    &prepared.retry_policy,
                                    retries,
                                    deadline,
                                    attempts,
                                )
                                .await?;
                                continue;
                            }
                            return Err(prepared::transport_error(
                                kind,
                                attempts,
                                attempts >= prepared.retry_policy.max_retries(),
                            ));
                        }
                    }
                }
                Err(AttemptError::Local(error)) => return Err(error),
                Err(AttemptError::Transport(kind)) => {
                    // exhausted 只反映网络尝试次数，方法不允许重试本身不会把它置为 true。
                    if can_retry_after {
                        retries += 1;
                        self.wait_for_retry_async(
                            &prepared.retry_policy,
                            retries,
                            deadline,
                            attempts,
                        )
                        .await?;
                        continue;
                    }
                    return Err(prepared::transport_error(
                        kind,
                        attempts,
                        attempts >= prepared.retry_policy.max_retries(),
                    ));
                }
            }
        }
    }

    /// 将模型转换为一次 reqwest 请求，单次 timeout 使用总预算的剩余值。
    async fn run_async_attempt(
        &self,
        prepared: &mut PreparedRequest,
        remaining: Duration,
        can_retry_after: bool,
    ) -> Result<reqwest::Response, AttemptError> {
        // 公开 Custom 变体可直接构造，因此方法和 header 在 provider 边界再次校验。
        let method = AsyncMethod::from_bytes(prepared.method.as_str().as_bytes())
            .map_err(|_| AttemptError::Local(HttpError::InvalidRequest { field: "method" }))?;
        let mut builder = self
            .async_client
            .request(method, prepared.url.as_str())
            .timeout(remaining);
        for entry in prepared.headers.entries() {
            let name = HeaderName::from_bytes(entry.name.as_bytes())
                .map_err(|_| AttemptError::Local(HttpError::InvalidHeaderName))?;
            let value = HeaderValue::from_bytes(&entry.value)
                .map_err(|_| AttemptError::Local(HttpError::InvalidHeaderValue))?;
            builder = builder.header(name, value);
        }
        // 仅在后续仍可能重试时保留正文副本；末次或不可重试尝试直接移交正文给 reqwest。
        let body = if can_retry_after {
            prepared.body.clone()
        } else {
            prepared.body.take()
        };
        if let Some(body) = body {
            builder = builder.body(body);
        }
        builder
            .send()
            .await
            .map_err(|error| AttemptError::Transport(map_reqwest_error(&error)))
    }

    /// 仅在总预算能容纳退避时异步等待，返回后重新确认 deadline。
    async fn wait_for_retry_async(
        &self,
        policy: &RetryPolicy,
        retry_number: u32,
        deadline: Instant,
        attempts: u32,
    ) -> Result<(), HttpError> {
        // 不让退避突破总预算，也不把预算不足误报为已经用尽网络尝试次数。
        let delay = policy.delay_for_retry(retry_number);
        let remaining = policy::remaining_until(deadline);
        if delay >= remaining {
            #[cfg(feature = "tracing")]
            http_trace::record_retry("async", retry_number, attempts, delay, "timeout");
            return Err(prepared::transport_error(
                HttpTransportErrorKind::Timeout,
                attempts,
                attempts >= policy.max_retries(),
            ));
        }
        // 等待可被取消；调度延迟可能超过目标值，因此醒来后重新检查剩余时间。
        time::sleep(delay).await;
        if Instant::now() >= deadline {
            #[cfg(feature = "tracing")]
            http_trace::record_retry("async", retry_number, attempts, delay, "timeout");
            return Err(prepared::transport_error(
                HttpTransportErrorKind::Timeout,
                attempts,
                attempts >= policy.max_retries(),
            ));
        }
        #[cfg(feature = "tracing")]
        http_trace::record_retry("async", retry_number, attempts, delay, "scheduled");
        Ok(())
    }
}

/// 读取有界响应 header 和正文；未知 Content-Length 时按 chunk 累计限制。
async fn read_async_response(
    mut response: reqwest::Response,
    limit: usize,
    attempts: u32,
) -> Result<HttpResponse, AttemptError> {
    // 先处理有界 header 与长度提示，避免为明显超限正文继续分配。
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
    // 有界参考 Content-Length 预分配缓冲区（上限封顶 1 MiB 且不超 limit），减少中等响应多次扩容。
    const MAX_INITIAL_BODY_PREALLOC: usize = 1024 * 1024;
    let initial_capacity = content_length
        .and_then(|length| usize::try_from(length).ok())
        .map_or_else(
            || limit.min(8192),
            |length| length.min(limit).min(MAX_INITIAL_BODY_PREALLOC),
        );
    // 每次追加前检查剩余字节预算，不能仅信任服务端声明的长度。
    let mut body = Vec::with_capacity(initial_capacity);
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
    Ok(HttpResponse::new(status, headers, body, attempts))
}

/// 使用 reqwest 的稳定类别接口脱敏；连接阶段 TLS 失败保持 Connection。
fn map_reqwest_error(error: &reqwest::Error) -> HttpTransportErrorKind {
    // reqwest 没有独立 TLS 判定接口，不用错误字符串猜测证书或握手失败。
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

    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;
    use tokio::time as tokio_time;

    use super::{HttpTransportErrorKind, map_reqwest_error};

    #[tokio::test]
    async fn map_reqwest_error_classifies_timeout_connect_protocol_and_other() {
        // 1. Timeout 分支：对端接受连接但保持静默直至触发请求超时。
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

        // 2. Connection 分支：向已释放的本地未监听端口建连。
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

        // 3. Protocol 分支：服务端返回非法 HTTP 响应行导致请求阶段协议解析失败。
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
        assert!(
            proto_err.is_request(),
            "unexpected proto_err: {proto_err:?}"
        );
        assert_eq!(
            map_reqwest_error(&proto_err),
            HttpTransportErrorKind::Protocol
        );
        let _ = proto_task.await;

        // 4. Other 分支：非请求/连接/超时的构建期非法 URL 错误。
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
