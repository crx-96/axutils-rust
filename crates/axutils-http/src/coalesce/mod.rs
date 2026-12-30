//! 16 分片锁 HTTP single-flight 合并与有界完成缓存状态机。
//!
//! 特点：
//! - 16 个独立分片锁隔离不同请求键的在途竞争，并通过全局原子计数精确约束 `max_inflight_keys`；
//! - 使用客户端实例级 [`RandomState`] 计算键摘要，取代固定种子哈希，抵御 HashDoS 碰撞；
//! - 区分正常完成结果与 Leader 取消信号（[`FlightOutcome::Cancelled`]），使 Follower 能在剩余
//!   deadline 内自动重新选举新 Leader 优雅恢复；
//! - 请求体与响应体均以 [`Bytes`] O(1) 零拷贝共享。

mod cache;
mod flight;

use std::{
    array,
    collections::{HashMap, hash_map::RandomState},
    hash::{BuildHasher, Hash, Hasher},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

use bytes::Bytes;

use self::cache::CompletedCache;
use crate::{
    deduplication::DeduplicationPolicy,
    error::HttpError,
    headers::{HttpHeaders, MAX_HEADER_BYTES},
    method::HttpMethod,
    prepared::{self, PreparedRequest},
    response::HttpResponse,
    retry::RetryPolicy,
};

#[cfg(feature = "async")]
pub(crate) use flight::{AsyncFlight, AsyncLeaderGuard};
#[cfg(feature = "sync")]
pub(crate) use flight::{SyncFlight, SyncLeaderGuard};

/// single-flight 在途索引分片数量（2 的幂，便于位与定位）。
const COALESCE_SHARDS: usize = 16;
/// 单个合并键允许携带的 Header 总字节上限。
const MAX_COALESCE_KEY_HEADERS_BYTES: usize = 64 * 1024;
/// 单个合并键允许关联的请求体字节上限（超出则绕过去重独立发送）。
const MAX_COALESCE_KEY_BODY_BYTES: usize = 64 * 1024;

/// 共享 single-flight 与完成缓存的不可变请求键。
///
/// 构造期使用所属客户端的实例级 [`RandomState`] 预计算 64 位哈希摘要；`PartialEq`/`Eq`
/// 仍逐字段完整比对，严禁仅靠摘要判定相等。
#[derive(Clone)]
pub(crate) struct RequestKey {
    /// 由客户端实例级 `RandomState` 预计算的语义哈希摘要。
    precomputed_hash: u64,
    /// HTTP 方法。
    method: HttpMethod,
    /// 规范化绝对 URL。
    url: String,
    /// 共享只读的有序 Header 集合。
    headers: Arc<HttpHeaders>,
    /// 显式选择合并时关联的零拷贝请求体（`None` 与空正文不等价）。
    body: Option<Bytes>,
    /// 最终生效的 `Copy` 重试策略。
    retry_policy: RetryPolicy,
    /// 最终生效的去重与完成缓存策略。
    deduplication_policy: DeduplicationPolicy,
}

impl RequestKey {
    /// 使用客户端实例级 `hash_builder` 一次性预计算哈希摘要并构造请求键。
    pub(crate) fn new(
        hash_builder: &RandomState,
        method: HttpMethod,
        url: String,
        headers: Arc<HttpHeaders>,
        body: Option<Bytes>,
        retry_policy: RetryPolicy,
        deduplication_policy: DeduplicationPolicy,
    ) -> Self {
        let mut hasher = hash_builder.build_hasher();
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

    /// 返回该键映射到的 16 分片索引（`0..16`）。
    #[inline]
    pub(crate) const fn shard_index(&self) -> usize {
        (self.precomputed_hash as usize) & (COALESCE_SHARDS - 1)
    }
}

impl Hash for RequestKey {
    /// 直接馈入构造期预计算摘要，避免在查询、插入与删除时重复遍历 URL、头与正文。
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.precomputed_hash.hash(state);
    }
}

impl PartialEq for RequestKey {
    /// 先用预计算摘要快速过滤不等项，再逐字段精确比较。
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

/// single-flight 完成槽内发布的最终结果类型。
#[derive(Clone)]
pub(crate) enum FlightOutcome {
    /// Leader 正常完成并发布响应或传输/本地错误。
    Completed(Result<HttpResponse, HttpError>),
    /// Leader 在发布结果前被外部取消或发生 panic，通知 Follower 重新选举新 Leader。
    Cancelled,
}

/// 分片角色判定结果。
pub(crate) enum DispatchRole<F> {
    /// 命中未到期的有界完成缓存，直接返回零拷贝共享响应。
    Cached(HttpResponse),
    /// 命中同键在途 Leader，跟随等待既有完成槽。
    Follower(Arc<F>),
    /// 成为当前键的唯一在途 Leader。
    Leader(Arc<F>),
    /// 全局在途键达到上限，绕过去重独立执行网络请求。
    Bypass,
}

/// 单个分片持有的在途请求映射表。
struct CoalesceShard<F> {
    /// 当前分片内活跃的在途 Leader 占位表。
    in_flight: HashMap<Arc<RequestKey>, Arc<F>, RandomState>,
}

impl<F> CoalesceShard<F> {
    /// 使用客户端实例级 `RandomState` 初始化空分片。
    fn new(hash_builder: RandomState) -> Self {
        Self {
            in_flight: HashMap::with_hasher(hash_builder),
        }
    }
}

/// 16 分片锁 single-flight 与有界完成缓存管理器。
///
/// 锁序不变量：若同时涉及缓存与分片，永远先短锁 `completed_cache` 并释放，再短锁目标 `shard`
/// 并释放，最后无锁唤醒等待者；绝不嵌套持双锁，从结构上杜绝死锁。
pub(crate) struct ShardedCoalesceState<F> {
    /// 客户端实例级随机哈希构建器，供键预哈希、16 分片与缓存复用。
    hash_builder: RandomState,
    /// 16 个独立互斥锁保护的在途分片表。
    shards: [Mutex<CoalesceShard<F>>; COALESCE_SHARDS],
    /// 跨全部分片的精确在途键原子总数。
    total_inflight: AtomicUsize,
    /// 有界完成缓存（仅在 `WithCompletedTtl` 模式下加锁访问）。
    completed_cache: Mutex<CompletedCache>,
}

impl<F> ShardedCoalesceState<F> {
    /// 创建 16 分片空合并状态，每个客户端实例拥有独立的随机哈希种子。
    pub(crate) fn new() -> Self {
        let hash_builder = RandomState::new();
        let shards = array::from_fn(|_| Mutex::new(CoalesceShard::new(hash_builder.clone())));
        let completed_cache = Mutex::new(CompletedCache::new(hash_builder.clone()));
        Self {
            hash_builder,
            shards,
            total_inflight: AtomicUsize::new(0),
            completed_cache,
        }
    }

    /// 按安全与容量约束为已准备请求构造共享键；不满足条件时返回 `None` 直接独立发送。
    pub(crate) fn make_key(&self, prepared: &PreparedRequest) -> Option<Arc<RequestKey>> {
        let safe_repeatable = prepared.method.is_idempotent_safe() && prepared.body.is_none();
        if !prepared.deduplication_policy.is_enabled()
            || (!safe_repeatable && !prepared.deduplication_opt_in)
        {
            return None;
        }
        const { assert!(MAX_HEADER_BYTES <= MAX_COALESCE_KEY_HEADERS_BYTES) };
        if prepared
            .body
            .as_ref()
            .is_some_and(|body| body.len() > MAX_COALESCE_KEY_BODY_BYTES)
        {
            return None;
        }
        Some(Arc::new(RequestKey::new(
            &self.hash_builder,
            prepared.method.clone(),
            prepared.url.as_str().to_owned(),
            Arc::clone(&prepared.headers),
            prepared.body.clone(),
            prepared.retry_policy,
            prepared.deduplication_policy,
        )))
    }

    /// 判定本次请求角色：按需查完成缓存，随后在目标分片锁内查/插在途表并精确约束全局上限。
    pub(crate) fn select_role(
        &self,
        key: &Arc<RequestKey>,
        policy: DeduplicationPolicy,
        create_flight: impl FnOnce() -> F,
    ) -> DispatchRole<F> {
        if policy.cache_enabled()
            && let Some(response) = recover_lock(&self.completed_cache).get(key, Instant::now())
        {
            return DispatchRole::Cached(response);
        }

        let mut shard = recover_lock(&self.shards[key.shard_index()]);
        if let Some(existing) = shard.in_flight.get(key) {
            return DispatchRole::Follower(Arc::clone(existing));
        }
        // 在分配完成槽前先原子预扣全局在途槽位，精确执行跨 16 分片的 `max_inflight_keys` 上限。
        if !try_reserve_slot(&self.total_inflight, policy.max_inflight_keys()) {
            return DispatchRole::Bypass;
        }
        let flight = Arc::new(create_flight());
        shard.in_flight.insert(Arc::clone(key), Arc::clone(&flight));
        DispatchRole::Leader(flight)
    }

    /// Leader 完成或取消时：按需先写入完成缓存，再精准移除当前 `flight` 占位并归还全局计数。
    pub(crate) fn finish_leader(
        &self,
        key: &Arc<RequestKey>,
        flight: &Arc<F>,
        prepared: &PreparedRequest,
        result: Option<&Result<HttpResponse, HttpError>>,
    ) {
        if prepared.deduplication_policy.cache_enabled()
            && let Some(Ok(response)) = result
            && prepared::cache_eligible(prepared, response)
        {
            recover_lock(&self.completed_cache).insert(
                Arc::clone(key),
                response.clone(),
                Instant::now() + prepared.deduplication_policy.ttl(),
                prepared.deduplication_policy.max_completed_entries(),
                prepared.deduplication_policy.max_cached_body_bytes(),
            );
        }

        let mut shard = recover_lock(&self.shards[key.shard_index()]);
        let matches_current = shard
            .in_flight
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, flight));
        if matches_current {
            shard.in_flight.remove(key);
            self.total_inflight.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// 通过无锁 CAS 循环原子预扣 1 个全局在途槽位；达到 `limit` 时返回 `false`。
fn try_reserve_slot(counter: &AtomicUsize, limit: usize) -> bool {
    let mut current = counter.load(Ordering::Acquire);
    loop {
        if current >= limit {
            return false;
        }
        match counter.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(actual) => current = actual,
        }
    }
}

/// 恢复被异常中断污染的短临界区互斥锁，确保清理与取消广播永不因中毒失效。
pub(crate) fn recover_lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
