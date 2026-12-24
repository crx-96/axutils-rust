//! HTTP single-flight 和有限完成缓存的内部状态。

mod cache;

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
#[cfg(feature = "http-async")]
use std::pin::pin;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

#[cfg(feature = "http-async")]
use tokio::{sync::Notify, time as tokio_time};

use self::cache::CompletedCache;
use super::DeduplicationPolicy;
use super::headers::HttpHeaders;
use super::policy::recover_lock;
use super::request::HttpMethod;
use super::{HttpError, HttpResponse, RetryPolicy};

/// 单个合并键允许复制的 header 名和值总字节数。
pub(super) const MAX_COALESCE_KEY_HEADERS_BYTES: usize = 64 * 1024;
/// 单个合并键允许复制的正文总字节数，超过时绕过去重。
pub(super) const MAX_COALESCE_KEY_BODY_BYTES: usize = 64 * 1024;

/// 描述可共享执行结果的方法、目标、内容及重试/缓存策略；各调用者的等待预算独立管理。
///
/// 构造时预计算全部 6 个语义字段的哈希摘要，减少缓存查询、在途登记与清理期间的重复递归哈希；
/// `PartialEq`/`Eq` 仍完整比对全部语义字段，不以哈希摘要替代相等性判断。
#[derive(Clone)]
pub(super) struct RequestKey {
    /// 预计算的语义字段哈希摘要，仅用于加速 HashMap 哈希与不等快筛。
    precomputed_hash: u64,
    /// 精确方法，避免不同操作被合并。
    method: HttpMethod,
    /// 规范化后的完整地址，包含查询参数。
    url: String,
    /// 顺序敏感的共享只读 header 集合，区分认证或内容协商变体且免去键构造深拷贝。
    headers: Arc<HttpHeaders>,
    /// 显式允许合并时保存的有限正文；None 与空正文不等同。
    body: Option<Vec<u8>>,
    /// 最终重试策略，防止不同尝试预算共用结果。
    retry_policy: RetryPolicy,
    /// 最终合并/缓存策略，防止不同 TTL 和容量策略共用结果。
    deduplication_policy: DeduplicationPolicy,
}

impl RequestKey {
    /// 构造合并键并一次性预计算全部语义字段的哈希摘要。
    pub(super) fn new(
        method: HttpMethod,
        url: String,
        headers: Arc<HttpHeaders>,
        body: Option<Vec<u8>>,
        retry_policy: RetryPolicy,
        deduplication_policy: DeduplicationPolicy,
    ) -> Self {
        let mut hasher = DefaultHasher::new();
        method.hash(&mut hasher);
        url.hash(&mut hasher);
        headers.hash(&mut hasher);
        body.hash(&mut hasher);
        retry_policy.hash(&mut hasher);
        deduplication_policy.hash(&mut hasher);
        Self {
            precomputed_hash: hasher.finish(),
            method,
            url,
            headers,
            body,
            retry_policy,
            deduplication_policy,
        }
    }
}

impl Hash for RequestKey {
    /// 直接馈入构造期预计算摘要，避免在多轮 HashMap 操作中重复扫描 URL、头和正文。
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.precomputed_hash.hash(state);
    }
}

impl PartialEq for RequestKey {
    /// 先以预计算摘要快速排除不相等项，再逐字段完整比对，严禁摘要碰撞误判相等。
    fn eq(&self, other: &Self) -> bool {
        self.precomputed_hash == other.precomputed_hash
            && self.method == other.method
            && self.url == other.url
            && self.headers == other.headers
            && self.body == other.body
            && self.retry_policy == other.retry_policy
            && self.deduplication_policy == other.deduplication_policy
    }
}

impl Eq for RequestKey {}

/// 状态锁内判定的本次请求调度角色，仅在 Leader 分支分配新的共享完成槽。
pub(super) enum DispatchRole<F> {
    /// 命中未到期的完成缓存，可直接返回共享响应。
    Cached(HttpResponse),
    /// 命中正在执行的相同请求，跟随等待既有完成槽。
    Follower(Arc<F>),
    /// 成为该键的首个执行者，负责驱动网络请求并发布结果。
    Leader(Arc<F>),
    /// 超过在途键上限，绕过去重独立执行网络请求。
    Bypass,
}

/// 单一执行端在短临界区内共享的合并索引与完成缓存。
///
/// 同步与异步路径各自持有独立实例，互不共享在途请求与完成缓存，仅复用相同的角色判定状态机。
pub(super) struct CoalesceState<F> {
    /// 当前执行中的 leader，follower 克隆对应 flight 后离开状态锁。
    pub(super) in_flight: HashMap<Arc<RequestKey>, Arc<F>>,
    /// 与当前执行端独立绑定的有限完成缓存。
    pub(super) cache: CompletedCache,
}

impl<F> CoalesceState<F> {
    /// 创建空的合并状态，不建立网络连接或启动后台任务。
    pub(super) fn new() -> Self {
        Self {
            in_flight: HashMap::new(),
            cache: CompletedCache::new(),
        }
    }

    /// 在短临界区内判定本次请求的调度角色；按需创建完成槽的闭包仅在 Leader 分支调用。
    pub(super) fn select_role(
        &mut self,
        key: &Arc<RequestKey>,
        deduplication_policy: &DeduplicationPolicy,
        create_flight: impl FnOnce() -> F,
    ) -> DispatchRole<F> {
        // 优先命中未到期完成缓存，其次跟随在途 leader，超额时绕过去重，仅 Leader 分支分配完成槽。
        if deduplication_policy.cache_enabled()
            && let Some(response) = self.cache.get(key, Instant::now())
        {
            DispatchRole::Cached(response)
        } else if let Some(existing) = self.in_flight.get(key) {
            DispatchRole::Follower(Arc::clone(existing))
        } else if self.in_flight.len() >= deduplication_policy.max_inflight_keys() {
            DispatchRole::Bypass
        } else {
            let flight = Arc::new(create_flight());
            self.in_flight.insert(Arc::clone(key), Arc::clone(&flight));
            DispatchRole::Leader(flight)
        }
    }
}

/// 同步执行路径在短临界区内共享的合并索引和完成缓存。
pub(super) type SyncState = CoalesceState<SyncFlight>;

/// 同步 leader 的单次完成槽，允许多个 follower 以各自 deadline 等待。
pub(super) struct SyncFlight {
    /// leader 首次发布的共享结果；None 表示尚未完成。
    result: Mutex<Option<Result<HttpResponse, HttpError>>>,
    /// 结果发布后唤醒同步等待者，不负责驱动网络调用。
    condition: Condvar,
}

impl SyncFlight {
    /// 创建尚未发布结果的同步执行槽。
    pub(super) fn new() -> Self {
        Self {
            result: Mutex::new(None),
            condition: Condvar::new(),
        }
    }

    /// 仅首次发布生效，随后唤醒所有同步 follower。
    pub(super) fn publish(&self, result: Result<HttpResponse, HttpError>) {
        // 结果与通知受同一临界区保护，等待者不会错过已经写入的完成值。
        let mut guard = recover_lock(&self.result);
        if guard.is_none() {
            *guard = Some(result);
            self.condition.notify_all();
        }
    }

    /// 等待共享结果直到自身 deadline；超时不会取消 leader。
    pub(super) fn wait(&self, deadline: Instant) -> Result<HttpResponse, HttpError> {
        let mut guard = recover_lock(&self.result);
        loop {
            // 每次唤醒都先读结果，再判断预算，兼容虚假唤醒与完成/超时竞争。
            if let Some(result) = guard.as_ref() {
                return result.clone();
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(HttpError::CoalescedWaitTimeout);
            }
            // 等待自动释放 mutex；恢复后同时检查计时结果与完成值。
            let (next_guard, wait_result) = self
                .condition
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard = next_guard;
            if wait_result.timed_out() && guard.is_none() {
                return Err(HttpError::CoalescedWaitTimeout);
            }
        }
    }
}

#[cfg(feature = "http-async")]
/// 异步执行路径专属的合并状态，不与同步连接池共享在途请求。
pub(super) type AsyncState = CoalesceState<AsyncFlight>;

#[cfg(feature = "http-async")]
/// 异步 leader 的单次完成槽；通知只用于唤醒，结果始终从 mutex 读取。
pub(super) struct AsyncFlight {
    /// leader 首次发布的共享结果；取消同样发布稳定错误。
    result: Mutex<Option<Result<HttpResponse, HttpError>>>,
    /// 通知异步 follower 重新读取结果，结果本身保存在 mutex 中。
    notify: Notify,
}

#[cfg(feature = "http-async")]
impl AsyncFlight {
    /// 创建尚未发布结果的异步执行槽。
    pub(super) fn new() -> Self {
        Self {
            result: Mutex::new(None),
            notify: Notify::new(),
        }
    }

    /// 首次发布结果并通知所有已登记的异步等待者，重复发布无副作用。
    pub(super) fn publish(&self, result: Result<HttpResponse, HttpError>) {
        let mut guard = recover_lock(&self.result);
        if guard.is_none() {
            *guard = Some(result);
            self.notify.notify_waiters();
        }
    }

    /// 以 follower 自身 deadline 等待结果，取消或超时都不影响 leader。
    pub(super) async fn wait(&self, deadline: Instant) -> Result<HttpResponse, HttpError> {
        loop {
            // 快速命中已发布结果，或拒绝已经用尽自身预算的等待。
            if let Some(result) = recover_lock(&self.result).as_ref() {
                return result.clone();
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(HttpError::CoalescedWaitTimeout);
            }
            // 栈上固定通知器免除每轮堆分配；先登记通知再复查结果，关闭丢失唤醒窗口。
            let mut notified = pin!(self.notify.notified());
            notified.as_mut().enable();
            if let Some(result) = recover_lock(&self.result).as_ref() {
                return result.clone();
            }
            if tokio_time::timeout(remaining, notified).await.is_err() {
                return Err(HttpError::CoalescedWaitTimeout);
            }
        }
    }
}

#[cfg(all(test, feature = "http-async"))]
mod tests {
    use std::mem;
    use std::time::{Duration, Instant};

    use super::AsyncFlight;

    #[test]
    fn async_flight_wait_future_stays_compact_with_stack_pin() {
        let flight = AsyncFlight::new();
        let fut = flight.wait(Instant::now() + Duration::from_secs(1));
        assert!(
            mem::size_of_val(&fut) <= 512,
            "stack-pinned AsyncFlight::wait future grew unexpectedly: {} bytes",
            mem::size_of_val(&fut)
        );
    }
}
