//! HTTP 有界完成缓存，按条目数与响应体总字节双重预算维护 FIFO 逐出与 O(1) 懒删除。

use std::{
    collections::{HashMap, VecDeque, hash_map::RandomState},
    sync::Arc,
    time::Instant,
};

use super::RequestKey;
use crate::response::HttpResponse;

/// 单条完成缓存项：共享响应、单调过期时间与代际号。
struct CacheEntry {
    /// O(1) 零拷贝共享的成功响应。
    response: HttpResponse,
    /// 写入时计算的单调过期时间点。
    expires_at: Instant,
    /// 单调递增代际编号，用于 O(1) 识别顺序队列中的陈旧墓碑。
    generation: u64,
}

/// 同时按条目数上限和响应体总字节上限受控的 FIFO 完成缓存。
pub(super) struct CompletedCache {
    /// 请求键到缓存项的索引表（使用客户端实例级 `RandomState`）。
    entries: HashMap<Arc<RequestKey>, CacheEntry, RandomState>,
    /// 插入顺序队列，保存 `(键, 代际)`；覆盖/过期产生的墓碑按硬上限压缩回收。
    order: VecDeque<(Arc<RequestKey>, u64)>,
    /// 当前缓存中所有响应体的累计字节数。
    body_bytes: usize,
    /// 下一次写入分配的代际号。
    next_generation: u64,
}

impl CompletedCache {
    /// 使用指定随机哈希构建器创建空缓存。
    pub(super) fn new(hash_builder: RandomState) -> Self {
        Self {
            entries: HashMap::with_hasher(hash_builder),
            order: VecDeque::new(),
            body_bytes: 0,
            next_generation: 0,
        }
    }

    /// 查询未到期的缓存响应；命中过期项时立即 O(1) 清理索引与字节计数。
    pub(super) fn get(&mut self, key: &RequestKey, now: Instant) -> Option<HttpResponse> {
        let entry = self.entries.get(key)?;
        if entry.expires_at > now {
            return Some(entry.response.clone());
        }
        self.remove_entry(key);
        self.maybe_compact_order();
        None
    }

    /// 在条目数与正文总字节预算内插入响应；超过总预算的单项直接跳过不污染已有缓存。
    pub(super) fn insert(
        &mut self,
        key: Arc<RequestKey>,
        response: HttpResponse,
        expires_at: Instant,
        max_entries: usize,
        max_body_bytes: usize,
    ) {
        let response_body_len = response.body().len();
        if response_body_len > max_body_bytes {
            return;
        }
        self.remove_entry(&key);
        while self.entries.len() >= max_entries
            || self.body_bytes.saturating_add(response_body_len) > max_body_bytes
        {
            let Some((oldest_key, oldest_gen)) = self.order.pop_front() else {
                break;
            };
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
        if self.next_generation == u64::MAX {
            self.compact_and_renumber();
        }
        let generation = self.next_generation;
        self.next_generation += 1;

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

    /// 从索引移除条目并扣减字节计数；顺序队列旧记录留待懒跳过或压缩清理。
    fn remove_entry(&mut self, key: &RequestKey) {
        if let Some(entry) = self.entries.remove(key) {
            self.body_bytes = self.body_bytes.saturating_sub(entry.response.body().len());
        }
    }

    /// 计算顺序队列允许容纳的墓碑硬上限，防止高频覆盖/过期导致队列膨胀。
    fn order_hard_limit(&self) -> usize {
        self.entries.len().saturating_mul(2).saturating_add(64)
    }

    /// 超过硬上限时原地压缩清除全部陈旧墓碑。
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

    /// 代际耗尽前按原 FIFO 顺序压缩队列并从 0 连续重编号。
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
    use std::{
        collections::hash_map::RandomState,
        sync::Arc,
        time::{Duration, Instant},
    };

    use bytes::Bytes;

    use super::CompletedCache;
    use crate::{
        coalesce::RequestKey, deduplication::DeduplicationPolicy, headers::HttpHeaders,
        method::HttpMethod, response::HttpResponse, retry::RetryPolicy,
    };

    fn test_key(builder: &RandomState, id: usize) -> Arc<RequestKey> {
        Arc::new(RequestKey::new(
            builder,
            HttpMethod::Get,
            format!("https://example.invalid/item/{id}"),
            Arc::new(HttpHeaders::new()),
            None,
            RetryPolicy::default(),
            DeduplicationPolicy::with_completed_ttl(Duration::from_secs(30), 8, 1024, 1024 * 1024)
                .unwrap(),
        ))
    }

    fn test_response(body: &'static [u8]) -> HttpResponse {
        HttpResponse::new(200, HttpHeaders::new(), Bytes::from_static(body), 1)
    }

    #[test]
    fn lazy_deletion_and_generation_rollover_preserve_fifo_eviction() {
        let builder = RandomState::new();
        let mut cache = CompletedCache::new(builder.clone());
        let now = Instant::now();
        let k1 = test_key(&builder, 1);
        let k2 = test_key(&builder, 2);
        let k3 = test_key(&builder, 3);

        // 连续覆盖 200 次触发墓碑压缩而不无界膨胀。
        for _ in 0..200 {
            cache.insert(
                Arc::clone(&k1),
                test_response(b"v"),
                now + Duration::from_secs(60),
                64,
                1024,
            );
            assert!(cache.order.len() <= cache.order_hard_limit());
        }

        // 模拟代际逼近 u64::MAX 重编号后仍保持 FIFO 逐出顺序。
        let mut rollover = CompletedCache::new(builder);
        rollover.next_generation = u64::MAX - 2;
        rollover.insert(
            Arc::clone(&k1),
            test_response(b"one"),
            now + Duration::from_secs(60),
            2,
            1024,
        );
        rollover.insert(
            Arc::clone(&k2),
            test_response(b"two"),
            now + Duration::from_secs(60),
            2,
            1024,
        );
        rollover.insert(
            Arc::clone(&k1),
            test_response(b"one-v2"),
            now + Duration::from_secs(60),
            2,
            1024,
        );
        assert!(rollover.next_generation < 10);
        rollover.insert(
            Arc::clone(&k3),
            test_response(b"three"),
            now + Duration::from_secs(60),
            2,
            1024,
        );
        assert!(rollover.get(&k2, now).is_none());
        assert_eq!(rollover.get(&k1, now).unwrap().body(), b"one-v2");
        assert_eq!(rollover.get(&k3, now).unwrap().body(), b"three");
    }
}
