//! 去重、完成缓存与共享执行结果策略。

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[cfg(feature = "http-async")]
use super::coalesce::AsyncFlight;
use super::coalesce::{
    MAX_COALESCE_KEY_BODY_BYTES, MAX_COALESCE_KEY_HEADERS_BYTES, RequestKey, SyncFlight,
};
use super::headers::MAX_HEADER_BYTES;
use super::prepared::{PreparedRequest, transport_error};
use super::{HttpClient, HttpError, HttpMethod, HttpResponse, HttpTransportErrorKind};

/// 返回本次调用在总 deadline 前仍可使用的传输时间。
pub(super) fn remaining_until(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// 判断当前尝试之后是否仍可按请求策略进行重试。
pub(super) fn can_retry(prepared: &PreparedRequest, attempts: u32) -> bool {
    prepared.retry_policy.can_retry_method(&prepared.method)
        && attempts < prepared.retry_policy.max_retries()
}

/// 构造总 deadline 用尽时的统一传输错误。
pub(super) fn deadline_error(prepared: &PreparedRequest, attempts: u32) -> HttpError {
    transport_error(
        HttpTransportErrorKind::Timeout,
        attempts,
        attempts >= prepared.retry_policy.max_retries(),
    )
}

impl HttpClient {
    /// 为满足安全和容量条件的请求构造共享的 single-flight/cache key。
    pub(super) fn coalesce_key(&self, prepared: &PreparedRequest) -> Option<Arc<RequestKey>> {
        // 默认只合并无正文的安全方法；其他请求需要请求级显式选择，不能由全局策略误启用。
        let safe_repeatable = prepared.method.is_idempotent_safe() && !prepared.has_body;
        if !prepared.deduplication_policy.is_enabled()
            || (!safe_repeatable && !prepared.deduplication_opt_in)
        {
            return None;
        }
        // HttpHeaders 硬上限与合并键 header 上限对齐，编译期锁死不变量避免运行期恒假分支。
        const { assert!(MAX_HEADER_BYTES <= MAX_COALESCE_KEY_HEADERS_BYTES) };
        // 正文键复制仍有独立容量预算；超出预算只绕过去重，不改变请求能否执行。
        if prepared
            .body
            .as_ref()
            .is_some_and(|body| body.len() > MAX_COALESCE_KEY_BODY_BYTES)
        {
            return None;
        }
        Some(Arc::new(RequestKey::new(
            prepared.method.clone(),
            prepared.url.as_str().to_owned(),
            Arc::clone(&prepared.headers),
            prepared.body.clone(),
            prepared.retry_policy.clone(),
            prepared.deduplication_policy.clone(),
        )))
    }

    /// 发布同步 leader 的结果，并在满足策略时写入完成缓存。
    fn finish_sync(
        &self,
        key: &Arc<RequestKey>,
        flight: &Arc<SyncFlight>,
        prepared: &PreparedRequest,
        result: &Result<HttpResponse, HttpError>,
    ) {
        // 同一状态锁下完成缓存写入和在途删除，使新请求不会落在两个状态之间。
        {
            let mut state = recover_lock(&self.sync_state);
            if prepared.deduplication_policy.cache_enabled()
                && let Ok(response) = result
                && cache_eligible(prepared, response)
            {
                state.cache.insert(
                    Arc::clone(key),
                    response.clone(),
                    Instant::now() + prepared.deduplication_policy.ttl(),
                    prepared.deduplication_policy.max_completed_entries(),
                    prepared.deduplication_policy.max_cached_body_bytes(),
                );
            }
            // 失败也必须撤销占位，释放键供后续新请求进入。
            state.in_flight.remove(key);
        }
        // 在外层状态锁释放后再发布结果并唤醒既有 follower，避免持外锁竞争完成槽锁与条件变量。
        flight.publish(result.clone());
    }

    /// 发布异步 leader 的结果，并在满足策略时写入完成缓存。
    #[cfg(feature = "http-async")]
    fn finish_async(
        &self,
        key: &Arc<RequestKey>,
        flight: &Arc<AsyncFlight>,
        prepared: &PreparedRequest,
        result: &Result<HttpResponse, HttpError>,
    ) {
        // 异步网络阶段不持锁；先在短临界区内原子完成缓存写入与在途删除。
        {
            let mut state = recover_lock(&self.async_state);
            if prepared.deduplication_policy.cache_enabled()
                && let Ok(response) = result
                && cache_eligible(prepared, response)
            {
                state.cache.insert(
                    Arc::clone(key),
                    response.clone(),
                    Instant::now() + prepared.deduplication_policy.ttl(),
                    prepared.deduplication_policy.max_completed_entries(),
                    prepared.deduplication_policy.max_cached_body_bytes(),
                );
            }
            // 取消或网络失败同样撤销在途键，不缓存错误结果。
            state.in_flight.remove(key);
        }
        // 释放外层状态锁后唤醒已持有 Arc<AsyncFlight> 的既有 follower。
        flight.publish(result.clone());
    }
}

/// 同步 leader 的 RAII guard，确保 panic 或提前返回不会让 follower 永久等待。
pub(super) struct SyncLeaderGuard<'a> {
    /// 借用拥有 in-flight 索引和缓存的客户端。
    client: &'a HttpClient,
    /// 本次 leader 已占用的共享请求键。
    key: Arc<RequestKey>,
    /// 所有 follower 等待的共享完成槽。
    flight: Arc<SyncFlight>,
    /// 本次 leader 独占的已验证请求，供传输与缓存策略读取。
    pub(super) prepared: PreparedRequest,
    /// 是否已经显式发布完成；否则 Drop 发布取消。
    finished: bool,
}

impl<'a> SyncLeaderGuard<'a> {
    /// 接管已经登记的同步 leader，占位清理责任由返回的守卫持有。
    pub(super) fn new(
        client: &'a HttpClient,
        key: Arc<RequestKey>,
        flight: Arc<SyncFlight>,
        prepared: PreparedRequest,
    ) -> Self {
        Self {
            client,
            key,
            flight,
            prepared,
            finished: false,
        }
    }

    /// 发布正常返回的成功或错误结果，并关闭 Drop 的取消兜底。
    pub(super) fn finish(
        mut self,
        result: Result<HttpResponse, HttpError>,
    ) -> Result<HttpResponse, HttpError> {
        self.finished = true;
        self.client
            .finish_sync(&self.key, &self.flight, &self.prepared, &result);
        result
    }
}

impl Drop for SyncLeaderGuard<'_> {
    /// 网络执行异常离开时撤销占位并告知 follower，避免其等待至无谓超时。
    fn drop(&mut self) {
        if !self.finished {
            self.client.finish_sync(
                &self.key,
                &self.flight,
                &self.prepared,
                &Err(HttpError::CoalescedRequestCancelled),
            );
        }
    }
}

/// 异步 leader 的 RAII guard，保持与同步路径相同的取消发布语义。
#[cfg(feature = "http-async")]
pub(super) struct AsyncLeaderGuard<'a> {
    /// 借用拥有异步 in-flight 索引和缓存的客户端。
    client: &'a HttpClient,
    /// 本次异步 leader 已占用的共享请求键。
    key: Arc<RequestKey>,
    /// 异步 follower 共享的完成槽。
    flight: Arc<AsyncFlight>,
    /// leader 独占的已验证请求。
    pub(super) prepared: PreparedRequest,
    /// 是否已显式发布完成；取消 future 时为 false。
    finished: bool,
}

#[cfg(feature = "http-async")]
impl<'a> AsyncLeaderGuard<'a> {
    /// 接管异步 leader；守卫随执行 future 一起被取消或正常完成。
    pub(super) fn new(
        client: &'a HttpClient,
        key: Arc<RequestKey>,
        flight: Arc<AsyncFlight>,
        prepared: PreparedRequest,
    ) -> Self {
        Self {
            client,
            key,
            flight,
            prepared,
            finished: false,
        }
    }

    /// 发布异步执行结果并标记已完成，防止 Drop 再发布取消。
    pub(super) fn finish(
        mut self,
        result: Result<HttpResponse, HttpError>,
    ) -> Result<HttpResponse, HttpError> {
        self.finished = true;
        self.client
            .finish_async(&self.key, &self.flight, &self.prepared, &result);
        result
    }
}

#[cfg(feature = "http-async")]
impl Drop for AsyncLeaderGuard<'_> {
    /// 被取消的 leader 仍同步清理共享状态；不创建后台重试或继续请求。
    fn drop(&mut self) {
        if !self.finished {
            self.client.finish_async(
                &self.key,
                &self.flight,
                &self.prepared,
                &Err(HttpError::CoalescedRequestCancelled),
            );
        }
    }
}

/// 判断响应是否可以进入受限的完成缓存。
pub(super) fn cache_eligible(prepared: &PreparedRequest, response: &HttpResponse) -> bool {
    // 仅缓存无正文 GET/HEAD 的成功响应，不把写请求、错误响应或任意 opt-in 直接视为可缓存。
    if !matches!(prepared.method, HttpMethod::Get | HttpMethod::Head)
        || prepared.has_body
        || !response.is_success()
    {
        return false;
    }
    // 单遍扫描请求头：认证、cookie、范围、条件请求及禁止缓存指令均不进入完成缓存。
    for (name, value) in prepared.headers.iter() {
        if name == "authorization"
            || name == "cookie"
            || name == "range"
            || name.starts_with("if-")
            || name == "pragma"
            || (name == "cache-control"
                && (contains_header_token(value, b"no-store")
                    || contains_header_token(value, b"no-cache")))
        {
            return false;
        }
    }
    // 单遍扫描响应头：尊重 Set-Cookie、Vary: * 及响应禁止缓存指令。
    for (name, value) in response.headers().iter() {
        if name == "set-cookie"
            || (name == "vary" && contains_header_token(value, b"*"))
            || (name == "cache-control"
                && (contains_header_token(value, b"no-store")
                    || contains_header_token(value, b"no-cache")))
        {
            return false;
        }
    }
    true
}

/// 在逗号分隔的 header 指令中查找忽略大小写的 token，零分配忽略可选参数与周围 ASCII 空白。
fn contains_header_token(value: &[u8], expected: &[u8]) -> bool {
    // Cache-Control 的 no-cache 可带字段参数；只比较等号之前的指令名称。
    value.split(|byte| *byte == b',').any(|part| {
        let directive = part.split(|byte| *byte == b'=').next().unwrap_or(part);
        directive.trim_ascii().eq_ignore_ascii_case(expected)
    })
}

/// 恢复被异常执行污染的短临界区锁，使后续清理与结果发布仍可继续。
pub(super) fn recover_lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::recover_lock;
    use crate::http::coalesce::{DispatchRole, SyncFlight};
    use crate::http::{
        DeduplicationPolicy, HttpClient, HttpConfig, HttpHeaders, HttpMethod, HttpRequest,
        HttpResponse,
    };

    #[test]
    fn unlock_before_publish_preserves_cache_hit_and_single_in_flight_invariant() {
        // 1. 启用完成缓存时：解锁与 publish 间隙到达的新请求应命中已写入缓存，旧 follower 仍获结果。
        let cache_policy =
            DeduplicationPolicy::with_completed_ttl(Duration::from_secs(30), 4, 8, 1024)
                .expect("cache policy");
        let client = HttpClient::new(
            HttpConfig::builder()
                .deduplication_policy(cache_policy)
                .build()
                .expect("config"),
        )
        .expect("client");
        let prepared = client
            .prepare(HttpRequest::new(HttpMethod::Get, "https://example.invalid/gap").expect("req"))
            .expect("prepared");
        let key = client.coalesce_key(&prepared).expect("key");
        let old_flight = match recover_lock(&client.sync_state).select_role(
            &key,
            &prepared.deduplication_policy,
            SyncFlight::new,
        ) {
            DispatchRole::Leader(flight) => flight,
            _ => panic!("first caller must be leader"),
        };
        let follower_flight = match recover_lock(&client.sync_state).select_role(
            &key,
            &prepared.deduplication_policy,
            SyncFlight::new,
        ) {
            DispatchRole::Follower(flight) => flight,
            _ => panic!("second caller must be follower"),
        };

        let follower = thread::spawn(move || {
            follower_flight
                .wait(Instant::now() + Duration::from_secs(2))
                .expect("follower response")
        });

        let response = HttpResponse::new(200, HttpHeaders::new(), b"cached-ok".to_vec(), 1);
        // 模拟解锁后、publish 前并发新请求落入间隙：外锁释放后缓存已就绪且旧在途已清。
        {
            let mut state = recover_lock(&client.sync_state);
            state.cache.insert(
                Arc::clone(&key),
                response.clone(),
                Instant::now() + Duration::from_secs(30),
                8,
                1024,
            );
            state.in_flight.remove(&key);
        }
        let gap_role = recover_lock(&client.sync_state).select_role(
            &key,
            &prepared.deduplication_policy,
            SyncFlight::new,
        );
        match gap_role {
            DispatchRole::Cached(cached) => assert_eq!(cached.body(), b"cached-ok"),
            _ => panic!("new request in unlock-before-publish gap should hit completed cache"),
        }
        old_flight.publish(Ok(response));
        assert_eq!(follower.join().expect("follower").body(), b"cached-ok");

        // 2. 非缓存模式：外锁释放后原 leader 已移出 in_flight，新请求成为唯一新 leader，
        //    不会产生双在途占位，既有 follower 经旧 Arc<SyncFlight> 仍收到单次发布。
        let inflight_only = DeduplicationPolicy::in_flight(4).expect("in-flight policy");
        let client2 = HttpClient::new(
            HttpConfig::builder()
                .deduplication_policy(inflight_only)
                .build()
                .expect("config"),
        )
        .expect("client2");
        let prepared2 = client2
            .prepare(
                HttpRequest::new(HttpMethod::Get, "https://example.invalid/gap-nc").expect("req"),
            )
            .expect("prepared2");
        let key2 = client2.coalesce_key(&prepared2).expect("key2");
        let old_flight2 = match recover_lock(&client2.sync_state).select_role(
            &key2,
            &prepared2.deduplication_policy,
            SyncFlight::new,
        ) {
            DispatchRole::Leader(flight) => flight,
            _ => panic!("leader expected"),
        };
        let follower_flight2 = Arc::clone(&old_flight2);
        let follower2 = thread::spawn(move || {
            follower_flight2
                .wait(Instant::now() + Duration::from_secs(2))
                .expect("follower2 response")
        });

        client2.finish_sync(
            &key2,
            &old_flight2,
            &prepared2,
            &Ok(HttpResponse::new(
                200,
                HttpHeaders::new(),
                b"old-ok".to_vec(),
                1,
            )),
        );
        assert_eq!(follower2.join().expect("follower2").body(), b"old-ok");
        assert!(recover_lock(&client2.sync_state).in_flight.is_empty());
        let next_role = recover_lock(&client2.sync_state).select_role(
            &key2,
            &prepared2.deduplication_policy,
            SyncFlight::new,
        );
        assert!(matches!(next_role, DispatchRole::Leader(_)));
        assert_eq!(recover_lock(&client2.sync_state).in_flight.len(), 1);
    }
}
