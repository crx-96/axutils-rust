//! 单锁 `HashMap + BinaryHeap`（`O(log N)`）有界内存缓存失效队列。
//!
//! 相对旧版 3.x 的核心升级：
//! - 私有化 [`RedisInvalidationConfig`] 全部字段，构造与变更均强制校验时间预算；
//! - 彻底消除双互斥锁嵌套与两遍全表扫描，单把互斥锁保护 `HashMap<Arc<str>, EntryState>`、
//!   最小堆 `BinaryHeap<Reverse<ScheduleItem>>` 与唯一后台 [`TaskGuard`]，实现 `O(log N)` 到期调度；
//! - 复用 [`axutils_rt::spawn_with_guard`] 与 [`axutils_rt::with_timeout`] 管理后台任务生命周期与超时。

mod config;
mod worker;

use std::{
    cmp::Reverse,
    collections::hash_map::Entry,
    fmt,
    sync::{Arc, PoisonError},
};

use axutils_rt::{TaskGuard, spawn_with_guard};
use tokio::time::Instant;

pub use self::config::{RedisInvalidationConfig, RedisInvalidationEnqueue, RedisInvalidationEvent};
use self::worker::{
    ClientResolver, EntryState, InvalidationObserver, ScheduleItem, Shared, emit_observer,
    run_worker,
};
use crate::{async_client::AsyncRedisClient, error::RedisError, telemetry};

/// 显式注入或惰性解析 [`AsyncRedisClient`]、按字符串键去重的有界内存缓存失效队列。
///
/// 队列采用单锁 `HashMap + BinaryHeap` 结构，到期取批与退避调度均为 `O(log N)` 复杂度；
/// 构造阶段不创建后台任务也不访问网络，首次有效 [`Self::enqueue`] 时在当前 Tokio runtime 中
/// 惰性启动唯一后台消费任务；队列析构时自动通过 [`TaskGuard`] 中止后台任务并释放全部待处理键。
pub struct RedisInvalidationQueue {
    /// 共享状态与唤醒通知。
    shared: Arc<Shared>,
    /// 异步 Redis 客户端提供器（支持即时注入或全局槽位惰性解析）。
    resolver: ClientResolver,
    /// 可选锁外事件观察回调。
    observer: Option<InvalidationObserver>,
    /// 经校验的不可变预算配置。
    config: Arc<RedisInvalidationConfig>,
}

impl RedisInvalidationQueue {
    /// 使用显式注入的异步客户端与已校验配置创建空队列（不要求 runtime，不访问网络）。
    pub fn new(client: AsyncRedisClient, config: RedisInvalidationConfig) -> Self {
        Self::with_client_resolver(config, move || Ok(client.clone()))
    }

    /// 使用惰性客户端提供器创建空队列，适用于应用装配早于全局客户端初始化的场景。
    ///
    /// 后台 worker 每批删除前调用 `resolver`；若返回错误则发射
    /// [`RedisInvalidationEvent::ClientUnavailable`] 并按配置的退避策略重新入队。
    pub fn with_client_resolver<F>(config: RedisInvalidationConfig, resolver: F) -> Self
    where
        F: Fn() -> Result<AsyncRedisClient, RedisError> + Send + Sync + 'static,
    {
        Self {
            shared: Arc::default(),
            resolver: Arc::new(resolver),
            observer: None,
            config: Arc::new(config),
        }
    }

    /// 注册锁外事件观察回调（如按业务操作打 `ERROR` 日志或上报指标）。
    ///
    /// 所有回调均保证在释放内部互斥锁之后执行，在回调中写日志或重入 [`Self::enqueue`] 不会死锁。
    #[must_use]
    pub fn with_observer<F>(mut self, observer: F) -> Self
    where
        F: Fn(&RedisInvalidationEvent) + Send + Sync + 'static,
    {
        self.observer = Some(Arc::new(observer));
        self
    }

    /// 同步投递拥有型缓存键；满容量时仍刷新已有键并拒绝新增不同键，不等待远端 `DEL` 完成。
    ///
    /// 即使传入空迭代器，若队列中仍有因先前缺少 Tokio runtime 滞留的待删条目，也会尝试
    /// 拉起后台 worker 自动恢复消费。
    pub fn enqueue(&self, keys: impl IntoIterator<Item = String>) -> RedisInvalidationEnqueue {
        let mut report = RedisInvalidationEnqueue::default();
        let mut should_notify = false;
        let now = Instant::now();

        {
            let mut guard = self
                .shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let state = &mut *guard;

            for key in keys {
                let len = state.entries.len();
                let key_arc: Arc<str> = Arc::from(key);
                match state.entries.entry(Arc::clone(&key_arc)) {
                    Entry::Occupied(mut slot) => {
                        let current = slot.get();
                        // 若该键已处于立即到期且 0 重试状态，无需重复压堆，保持 O(1) 刷新。
                        if current.retries > 0 || current.due > now {
                            let generation = state.next_generation;
                            state.next_generation = state.next_generation.wrapping_add(1);
                            slot.insert(EntryState {
                                generation,
                                retries: 0,
                                due: now,
                            });
                            state.schedule.push(Reverse(ScheduleItem {
                                due: now,
                                generation,
                                key: key_arc,
                            }));
                        }
                        report.accepted = report.accepted.saturating_add(1);
                    }
                    Entry::Vacant(slot) => {
                        if len >= self.config.capacity() {
                            report.rejected = report.rejected.saturating_add(1);
                            continue;
                        }
                        let generation = state.next_generation;
                        state.next_generation = state.next_generation.wrapping_add(1);
                        slot.insert(EntryState {
                            generation,
                            retries: 0,
                            due: now,
                        });
                        state.schedule.push(Reverse(ScheduleItem {
                            due: now,
                            generation,
                            key: key_arc,
                        }));
                        report.accepted = report.accepted.saturating_add(1);
                    }
                }
            }
            state.compact_heap_if_needed();

            if !state.entries.is_empty() && !state.closed {
                if state.worker.as_ref().is_none_or(TaskGuard::is_finished) {
                    match spawn_with_guard(run_worker(
                        Arc::clone(&self.shared),
                        Arc::clone(&self.resolver),
                        self.observer.clone(),
                        Arc::clone(&self.config),
                    )) {
                        Ok(guard) => state.worker = Some(guard),
                        Err(_) => report.worker_error = Some(RedisError::RuntimeRequired),
                    }
                }
                should_notify = true;
            }
        }

        if should_notify {
            self.shared.ready.notify_one();
        }
        // 在锁外发射脱敏观测事件与用户回调，避免自定义 subscriber 或回调重入引发死锁。
        if report.rejected > 0 {
            telemetry::record_invalidation("queue_full", report.rejected, None);
            emit_observer(
                &self.observer,
                &RedisInvalidationEvent::QueueFull {
                    dropped: report.rejected,
                },
            );
        }
        if let Some(error) = &report.worker_error {
            telemetry::record_invalidation("runtime_unavailable", 0, Some(error));
            emit_observer(&self.observer, &RedisInvalidationEvent::RuntimeUnavailable);
        }
        report
    }
}

impl Drop for RedisInvalidationQueue {
    /// 置关闭标记并在锁外释放 [`TaskGuard`] 以立即中止后台 worker，杜绝循环引用泄漏。
    fn drop(&mut self) {
        let guard = {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.closed = true;
            state.worker.take()
        };
        drop(guard);
    }
}

impl fmt::Debug for RedisInvalidationQueue {
    /// 仅输出不可变预算配置，不获取队列锁，也不输出客户端或待处理键内容。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RedisInvalidationQueue")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}
