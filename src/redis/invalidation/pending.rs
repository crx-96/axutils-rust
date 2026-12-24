//! 待处理键的短临界区状态转换；网络与定时等待均由外层 worker 执行。

use std::{
    collections::{BTreeMap, btree_map::Entry},
    sync::{Mutex, PoisonError},
};

use ::tokio::{sync::Notify, time::Instant};

#[cfg(feature = "tracing")]
use crate::telemetry::redis_invalidation as invalidation_trace;

use super::{RedisInvalidationConfig, RedisInvalidationEnqueue};

/// 一个已取出、不计入待处理容量的批次；顺序为键的字符串顺序。
pub(super) type Batch = Vec<(String, Attempt)>;

/// 生产者与唯一消费者共享的映射及可保留许可的唤醒信号。
#[derive(Default)]
pub(super) struct Pending {
    /// 最新的待处理失效请求；键离开映射即成为在途项，容量可由新请求使用。
    entries: Mutex<BTreeMap<String, Attempt>>,
    /// 唤醒唯一 worker；没有等待者时保留一次许可，避免空队列竞态丢失唤醒。
    pub(super) ready: Notify,
}

/// 一个键的下一次尝试状态；不记录业务实体或缓存内容。
pub(super) struct Attempt {
    /// 已安排的重试次数，同时作为下一次退避间隔下标；初次投递为零。
    retries: usize,
    /// 允许删除的单调时钟时刻；使用 Tokio 时钟以保持超时、退避与暂停时间一致。
    due: Instant,
}

impl Pending {
    /// 在一个临界区内逐项去重、重置到期与预算，并返回容量反馈及是否仍有条目。
    pub(super) fn enqueue(
        &self,
        keys: impl IntoIterator<Item = String>,
        capacity: usize,
    ) -> (RedisInvalidationEnqueue, bool) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let mut report = RedisInvalidationEnqueue::default();
        let now = Instant::now();
        // 只拒绝新增不同键；重复投递即使满容量也代表一项新的失效意图，通过单次 entry 查找完成去重与插入。
        for key in keys {
            let len = entries.len();
            match entries.entry(key) {
                Entry::Occupied(mut slot) => {
                    slot.insert(Attempt {
                        retries: 0,
                        due: now,
                    });
                    report.accepted = report.accepted.saturating_add(1);
                }
                Entry::Vacant(slot) => {
                    if len >= capacity {
                        report.rejected = report.rejected.saturating_add(1);
                        continue;
                    }
                    slot.insert(Attempt {
                        retries: 0,
                        due: now,
                    });
                    report.accepted = report.accepted.saturating_add(1);
                }
            }
        }
        (report, !entries.is_empty())
    }

    /// 按键序原地移出到期批次，首个超大键可单独成批。仅空批次返回下一次唤醒时间。
    pub(super) fn take_batch(
        &self,
        config: &RedisInvalidationConfig,
        now: Instant,
    ) -> (Batch, Option<Instant>) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let mut take_count = 0usize;
        let mut bytes = 0usize;
        let mut next_due: Option<Instant> = None;

        // 先只读确定可移出的到期条目数：达到项数或字节上限立即早停，避免 extract_if 触发字节边界后全表扫描。
        for (key, attempt) in entries.iter() {
            if attempt.due > now {
                // 仅在尚未选中任何到期键时跟踪最早唤醒时刻，避免空批次二次全表扫描。
                if take_count == 0 {
                    next_due = Some(next_due.map_or(attempt.due, |min| min.min(attempt.due)));
                }
                continue;
            }
            if take_count > 0 && key.len() > config.batch_bytes.saturating_sub(bytes) {
                break;
            }
            take_count += 1;
            bytes = bytes.saturating_add(key.len());
            if take_count >= config.batch_items {
                break;
            }
        }

        // 只有 worker 即将等待时才返回最早到期时间，空映射返回 None 以等待新投递。
        if take_count == 0 {
            return (Vec::new(), next_due);
        }

        // 在同一临界区内按已算出的有界条数预分配容器并原地移出前 take_count 个到期条目，
        // 避免过滤迭代器下界为 0 导致多次扩容重分配，也不克隆键或二次查找。
        let mut batch = Vec::with_capacity(take_count);
        batch.extend(
            entries
                .extract_if(.., |_, attempt| attempt.due <= now)
                .take(take_count),
        );
        (batch, None)
    }

    /// 为旧失败批次安排下一次退避；已有同键总是代表更新的请求，不覆盖或延迟它。
    pub(super) fn retry(&self, batch: Batch, config: &RedisInvalidationConfig, now: Instant) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let mut full = 0usize;
        let mut exhausted = 0usize;
        let mut unrepresentable = 0usize;
        for (key, attempt) in batch {
            let len = entries.len();
            // 单次 entry 查找先判新请求优先，避免已被新请求取代的失败误报容量或耗尽。
            let Entry::Vacant(slot) = entries.entry(key) else {
                continue;
            };
            let Some(delay) = config.retry_delays.get(attempt.retries) else {
                exhausted += 1;
                continue;
            };
            if len >= config.capacity {
                full += 1;
                continue;
            }
            let Some(due) = now.checked_add(*delay) else {
                // 构造时虽已校验，长期运行仍防御 deadline 溢出；丢弃该旧请求而不 panic。
                unrepresentable += 1;
                continue;
            };
            slot.insert(Attempt {
                retries: attempt.retries + 1,
                due,
            });
        }
        drop(entries);
        // 锁外按分类汇总诊断，不把键或每项内容传给 subscriber。
        for (_event, count) in [
            ("queue_full", full),
            ("retry_exhausted", exhausted),
            ("retry_deadline_unrepresentable", unrepresentable),
        ] {
            if count > 0 {
                #[cfg(feature = "tracing")]
                invalidation_trace::record(_event, count, None);
            }
        }
    }
}
