//! HTTP 有界完成缓存，按条数与正文总字节双重预算维护插入顺序逐出。

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Instant;

use super::RequestKey;
use crate::http::HttpResponse;

/// 已完成响应及其显式 TTL 到期时间与代际编号。
struct CacheEntry {
    /// 成功响应，头与正文均通过 Arc 与返回值共享。
    response: HttpResponse,
    /// 完成时计算的单调时钟到期点。
    expires_at: Instant,
    /// 写入时分配的单调代际编号，用于 O(1) 懒删除并识别顺序队列中的陈旧占位项。
    generation: u64,
}

/// 同时按条目数和正文总字节限制的插入顺序缓存。
pub(in crate::http) struct CompletedCache {
    /// 请求键到响应的有界索引，使用 `Arc<RequestKey>` 避免队列与索引双份深拷贝。
    entries: HashMap<Arc<RequestKey>, CacheEntry>,
    /// 插入顺序队列，保存 `(键, 代际)`；覆盖/过期后旧节点按代际懒跳过，并受硬上限压缩回收。
    order: VecDeque<(Arc<RequestKey>, u64)>,
    /// 缓存内所有响应正文长度之和，用于总字节预算。
    body_bytes: usize,
    /// 下一次写入分配的代际号；触及 `u64::MAX` 前触发全量压缩与重编号。
    next_generation: u64,
}

impl CompletedCache {
    /// 创建不预分配响应容量的空缓存。
    pub(super) fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            body_bytes: 0,
            next_generation: 0,
        }
    }

    /// 返回未到期的共享响应；命中到期项时 O(1) 清理索引与字节计数，陈旧队列项按上限懒回收。
    pub(super) fn get(&mut self, key: &RequestKey, now: Instant) -> Option<HttpResponse> {
        // 单次查找判断有效期，TTL 使用单调时间，读取不会续期或改变逐出顺序。
        let entry = self.entries.get(key)?;
        if entry.expires_at > now {
            return Some(entry.response.clone());
        }
        self.remove_entry(key);
        self.maybe_compact_order();
        None
    }

    /// 在容量预算内插入响应，按最早插入项逐出；超过单项预算时直接跳过。
    pub(in crate::http) fn insert(
        &mut self,
        key: Arc<RequestKey>,
        response: HttpResponse,
        expires_at: Instant,
        max_entries: usize,
        max_body_bytes: usize,
    ) {
        // 大于整体正文预算的单项不能进入缓存，避免为永远放不下的项逐出其他结果；
        // max_entries 由 DeduplicationPolicy 保证 >= 1。
        let response_body_len = response.body().len();
        if response_body_len > max_body_bytes {
            return;
        }
        // 覆盖旧键前先 O(1) 撤销索引与字节计数，旧队列项由代际号懒跳过。
        self.remove_entry(&key);
        while self.entries.len() >= max_entries
            || self.body_bytes.saturating_add(response_body_len) > max_body_bytes
        {
            let Some((oldest_key, oldest_gen)) = self.order.pop_front() else {
                break;
            };
            // 仅当队首代际仍与活跃索引一致时才执行真实逐出，陈旧墓碑直接丢弃。
            if self
                .entries
                .get(&oldest_key)
                .is_some_and(|entry| entry.generation == oldest_gen)
            {
                let entry = self
                    .entries
                    .remove(&oldest_key)
                    .expect("活跃缓存条目必存在");
                self.body_bytes = self.body_bytes.saturating_sub(entry.response.body().len());
            }
        }
        // 代际号即将溢出时先压缩并重编号，确保 FIFO 顺序与代际唯一性永不回绕失效。
        if self.next_generation == u64::MAX {
            self.compact_and_renumber();
        }
        let generation = self.next_generation;
        self.next_generation += 1;

        // 预算检查完成后统一提交顺序、索引和字节计数，并检查队列硬上限。
        self.body_bytes += response_body_len;
        self.order.push_back((Arc::clone(&key), generation));
        self.entries.insert(
            key,
            CacheEntry {
                response,
                expires_at,
                generation,
            },
        );
        self.maybe_compact_order();
    }

    /// 仅从索引移除条目并更新字节计数；顺序队列中的旧代际记录留待懒跳过或压缩清理。
    fn remove_entry(&mut self, key: &RequestKey) {
        if let Some(entry) = self.entries.remove(key) {
            self.body_bytes = self.body_bytes.saturating_sub(entry.response.body().len());
        }
    }

    /// 计算顺序队列允许容纳的墓碑硬上限，防止高频覆盖/过期导致队列无界增长。
    fn order_hard_limit(&self) -> usize {
        self.entries.len().saturating_mul(2).saturating_add(64)
    }

    /// 当顺序队列长度超过硬上限时压缩移除全部陈旧墓碑，维持有界内存。
    fn maybe_compact_order(&mut self) {
        if self.order.len() > self.order_hard_limit() {
            let entries = &self.entries;
            self.order.retain(|(key, generation)| {
                entries
                    .get(key)
                    .is_some_and(|entry| entry.generation == *generation)
            });
        }
    }

    /// 压缩顺序队列并为全部存活条目按原 FIFO 顺序从 0 连续重编号，彻底消除代际溢出风险。
    fn compact_and_renumber(&mut self) {
        let mut compacted = VecDeque::with_capacity(self.entries.len());
        let mut next = 0u64;
        for (key, generation) in self.order.drain(..) {
            if let Some(entry) = self.entries.get_mut(&key)
                && entry.generation == generation
            {
                entry.generation = next;
                compacted.push_back((key, next));
                next += 1;
            }
        }
        self.order = compacted;
        self.next_generation = next;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::CompletedCache;
    use crate::http::{
        DeduplicationPolicy, HttpHeaders, HttpMethod, HttpResponse, RetryPolicy,
        coalesce::RequestKey,
    };

    fn test_key(id: usize) -> Arc<RequestKey> {
        Arc::new(RequestKey::new(
            HttpMethod::Get,
            format!("https://example.invalid/item/{id}"),
            Arc::new(HttpHeaders::new()),
            None,
            RetryPolicy::default(),
            DeduplicationPolicy::with_completed_ttl(Duration::from_secs(30), 8, 1024, 1024 * 1024)
                .expect("policy"),
        ))
    }

    fn test_response(body: &[u8]) -> HttpResponse {
        HttpResponse::new(200, HttpHeaders::new(), body.to_vec(), 1)
    }

    #[test]
    fn lazy_deletion_enforces_hard_queue_cap_across_overwrite_and_expiry_churn() {
        let mut cache = CompletedCache::new();
        let now = Instant::now();
        let key = test_key(1);

        // 反复覆盖同一键 500 次，验证顺序队列始终被硬上限压缩回收而不会线性膨胀。
        for index in 0..500usize {
            cache.insert(
                Arc::clone(&key),
                test_response(format!("v{index}").as_bytes()),
                now + Duration::from_secs(60),
                64,
                1024 * 1024,
            );
            assert!(
                cache.order.len() <= cache.order_hard_limit(),
                "order len {} exceeded hard limit {}",
                cache.order.len(),
                cache.order_hard_limit()
            );
        }
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.get(&key, now).expect("latest entry").body(), b"v499");

        // 验证 1024 项过期后读取同样触发懒删除与有界压缩。
        let mut many = CompletedCache::new();
        for id in 0..1024usize {
            many.insert(
                test_key(id),
                test_response(b"ok"),
                now + Duration::from_millis(10),
                1024,
                1024 * 1024,
            );
        }
        assert_eq!(many.entries.len(), 1024);
        assert_eq!(many.body_bytes, 2048);
        let expired_at = now + Duration::from_millis(20);
        for id in 0..1024usize {
            assert!(many.get(&test_key(id), expired_at).is_none());
        }
        assert_eq!(many.entries.len(), 0);
        assert_eq!(many.body_bytes, 0);
        assert!(many.order.len() <= many.order_hard_limit());
    }

    #[test]
    fn generation_overflow_compacts_and_preserves_fifo_eviction_order() {
        let mut cache = CompletedCache::new();
        let now = Instant::now();
        let k1 = test_key(1);
        let k2 = test_key(2);
        let k3 = test_key(3);

        // 模拟代际逼近 u64::MAX，插入 k1、k2 后触发溢出压缩重编号并继续按 FIFO 逐出。
        cache.next_generation = u64::MAX - 2;
        cache.insert(
            Arc::clone(&k1),
            test_response(b"one"),
            now + Duration::from_secs(60),
            2,
            1024,
        );
        cache.insert(
            Arc::clone(&k2),
            test_response(b"two"),
            now + Duration::from_secs(60),
            2,
            1024,
        );
        assert_eq!(cache.next_generation, u64::MAX);

        // 覆盖 k1 使 k2 成为最早项，同时触发 u64::MAX 重编号。
        cache.insert(
            Arc::clone(&k1),
            test_response(b"one-v2"),
            now + Duration::from_secs(60),
            2,
            1024,
        );
        assert!(cache.next_generation < 10);
        assert_eq!(cache.order.len(), 2);

        // 插入 k3 应逐出最早的 k2，保留最新覆盖的 k1 与 k3。
        cache.insert(
            Arc::clone(&k3),
            test_response(b"three"),
            now + Duration::from_secs(60),
            2,
            1024,
        );
        assert!(cache.get(&k2, now).is_none());
        assert_eq!(cache.get(&k1, now).expect("k1").body(), b"one-v2");
        assert_eq!(cache.get(&k3, now).expect("k3").body(), b"three");
    }
}
