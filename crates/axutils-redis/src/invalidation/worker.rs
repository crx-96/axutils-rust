//! 失效队列的内部单锁状态机（`HashMap + BinaryHeap`）与唯一后台消费 worker 实现。

use std::{
    cmp::{Ordering, Reverse},
    collections::{BinaryHeap, HashMap},
    sync::{Arc, Mutex, PoisonError},
};

use axutils_rt::{TaskGuard, with_timeout};
use tokio::{sync::Notify, task, time::Instant};

use super::config::{RedisInvalidationConfig, RedisInvalidationEvent};
use crate::{async_client::AsyncRedisClient, error::RedisError, telemetry};

/// 惰性解析异步 Redis 客户端的共享函数对象。
pub(super) type ClientResolver =
    Arc<dyn Fn() -> Result<AsyncRedisClient, RedisError> + Send + Sync>;

/// 锁外接收失效队列事件的共享观察回调。
pub(super) type InvalidationObserver = Arc<dyn Fn(&RedisInvalidationEvent) + Send + Sync>;

/// 已取出、脱离容量计数的在途删除批次。
type Batch = Vec<(Arc<str>, usize)>;

/// 单个待处理键的当前状态（配合代次号实现 `BinaryHeap` 惰性删除）。
pub(super) struct EntryState {
    /// 单调递增代次号，用于 `O(1)` 识别并丢弃堆中过期的旧调度条目。
    pub(super) generation: u64,
    /// 已完成的失败重试次数（初次投递为 `0`）。
    pub(super) retries: usize,
    /// 允许发往 Redis 删除的最早单调时间戳。
    pub(super) due: Instant,
}

/// 最小堆中的调度项：按 `(due, generation, key)` 升序弹出最早到期项。
#[derive(Eq, PartialEq)]
pub(super) struct ScheduleItem {
    /// 计划执行时刻。
    pub(super) due: Instant,
    /// 写入时刻对应的代次号；与 `HashMap` 中记录不一致时视作已失效条目。
    pub(super) generation: u64,
    /// 与 `HashMap` 共享引用计数的不可变键字符串，零额外堆复制。
    pub(super) key: Arc<str>,
}

impl Ord for ScheduleItem {
    fn cmp(&self, other: &Self) -> Ordering {
        self.due
            .cmp(&other.due)
            .then_with(|| self.generation.cmp(&other.generation))
            .then_with(|| self.key.cmp(&other.key))
    }
}

impl PartialOrd for ScheduleItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 单把互斥锁保护的全部队列状态：去重映射、最小堆与唯一后台 worker 句柄。
#[derive(Default)]
pub(super) struct QueueState {
    /// 当前待处理的最新键状态映射。
    pub(super) entries: HashMap<Arc<str>, EntryState>,
    /// 按最早到期时间排序的最小堆。
    pub(super) schedule: BinaryHeap<Reverse<ScheduleItem>>,
    /// 单调递增代次计数器。
    pub(super) next_generation: u64,
    /// 唯一后台消费任务守卫；仅由外层 `RedisInvalidationQueue::drop` 移出并中止。
    pub(super) worker: Option<TaskGuard<()>>,
    /// 队列外层句柄是否已析构。
    pub(super) closed: bool,
}

impl QueueState {
    /// 分配下一个单调递增代次号。
    pub(super) fn alloc_generation(&mut self) -> u64 {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1);
        generation
    }

    /// 当惰性失效条目过多时原地压缩最小堆，保证堆体积始终严格受 `O(capacity)` 约束。
    pub(super) fn compact_heap_if_needed(&mut self) {
        let threshold = self.entries.len().saturating_mul(4).max(64);
        if self.schedule.len() <= threshold {
            return;
        }
        let mut rebuilt = BinaryHeap::with_capacity(self.entries.len());
        for (key, entry) in &self.entries {
            rebuilt.push(Reverse(ScheduleItem {
                due: entry.due,
                generation: entry.generation,
                key: Arc::clone(key),
            }));
        }
        self.schedule = rebuilt;
    }

    /// 丢弃堆顶所有已失效（已被删除或已被新代次替代）的条目。
    fn discard_stale_top(&mut self) {
        while let Some(Reverse(top)) = self.schedule.peek() {
            let is_live = self
                .entries
                .get(&top.key)
                .is_some_and(|entry| entry.generation == top.generation);
            if is_live {
                break;
            }
            self.schedule.pop();
        }
    }
}

/// 生产者与唯一后台任务共享的核心同步结构（不反向持有队列外层句柄，绝无引用环）。
#[derive(Default)]
pub(super) struct Shared {
    /// 单一互斥锁保护全部队列状态，彻底消除双锁嵌套。
    pub(super) state: Mutex<QueueState>,
    /// 唤醒唯一后台 worker 的通知原语（无等待者时保留 1 枚许可）。
    pub(super) ready: Notify,
}

/// 若已注册观察器，在锁外发射单条事件。
pub(super) fn emit_observer(
    observer: &Option<InvalidationObserver>,
    event: &RedisInvalidationEvent,
) {
    if let Some(callback) = observer {
        callback(event);
    }
}

/// 唯一后台消费者：短锁 `O(log N)` 取批、锁外解析客户端并执行 `DEL`、失败后按剩余预算回队。
pub(super) async fn run_worker(
    shared: Arc<Shared>,
    resolver: ClientResolver,
    observer: Option<InvalidationObserver>,
    config: Arc<RedisInvalidationConfig>,
) {
    let _exit = WorkerExit {
        observer: observer.clone(),
    };
    loop {
        let (batch, wake_at) = take_batch(&shared, &config, Instant::now());
        if batch.is_empty() {
            if let Some(due) = wake_at {
                let _ = with_timeout(
                    due.saturating_duration_since(Instant::now()),
                    shared.ready.notified(),
                )
                .await;
            } else {
                shared.ready.notified().await;
            }
            continue;
        }

        let client = match (resolver)() {
            Ok(client) => client,
            Err(error) => {
                telemetry::record_invalidation("client_unavailable", batch.len(), Some(&error));
                emit_observer(&observer, &RedisInvalidationEvent::ClientUnavailable);
                retry_batch(&shared, batch, &config, Instant::now(), &observer);
                task::yield_now().await;
                continue;
            }
        };

        let result = if Instant::now().checked_add(config.io_timeout()).is_none() {
            Err(RedisError::invalid_config("io_timeout"))
        } else {
            let keys: Vec<KeyBytes> = batch
                .iter()
                .map(|(key, _)| KeyBytes(Arc::clone(key)))
                .collect();
            match with_timeout(config.io_timeout(), client.delete_many(keys)).await {
                Ok(inner) => inner,
                Err(_) => Err(RedisError::Timeout),
            }
        };

        if let Err(error) = result {
            telemetry::record_invalidation("delete_failed", batch.len(), Some(&error));
            emit_observer(
                &observer,
                &RedisInvalidationEvent::DeleteFailed {
                    batch_len: batch.len(),
                    error,
                },
            );
            retry_batch(&shared, batch, &config, Instant::now(), &observer);
        }
        // 每批结束后主动让出调度权，确保零退避失败循环不会饿死同线程其他任务并及时响应 abort。
        task::yield_now().await;
    }
}

/// 在单次短临界区内从最小堆以 `O(log N)` 取出到期批次；若无到期项则 `O(1)` 返回堆顶下次唤醒时刻。
fn take_batch(
    shared: &Shared,
    config: &RedisInvalidationConfig,
    now: Instant,
) -> (Batch, Option<Instant>) {
    let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
    state.discard_stale_top();

    let Some(Reverse(first)) = state.schedule.peek() else {
        return (Vec::new(), None);
    };
    if first.due > now {
        return (Vec::new(), Some(first.due));
    }

    let mut batch = Vec::with_capacity(config.batch_items().min(state.entries.len()));
    let mut bytes = 0usize;

    while batch.len() < config.batch_items() {
        state.discard_stale_top();
        let Some(Reverse(top)) = state.schedule.peek() else {
            break;
        };
        if top.due > now {
            break;
        }
        if !batch.is_empty() && top.key.len() > config.batch_bytes().saturating_sub(bytes) {
            break;
        }
        let Reverse(item) = state.schedule.pop().expect("peek 已确认堆非空");
        if let Some(entry) = state.entries.remove(&item.key) {
            bytes = bytes.saturating_add(item.key.len());
            batch.push((item.key, entry.retries));
        }
    }

    (batch, None)
}

/// 将失败批次按剩余退避预算重新入队；若在途期间已有新投递则跳过，绝不覆盖新请求。
fn retry_batch(
    shared: &Shared,
    batch: Batch,
    config: &RedisInvalidationConfig,
    now: Instant,
    observer: &Option<InvalidationObserver>,
) {
    let mut full = 0usize;
    let mut exhausted = 0usize;
    let mut unrepresentable = 0usize;

    {
        let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        for (key, retries) in batch {
            let len = state.entries.len();
            if state.entries.contains_key(&key) {
                continue;
            }
            let Some(delay) = config.retry_delays().get(retries) else {
                exhausted += 1;
                continue;
            };
            if len >= config.capacity() {
                full += 1;
                continue;
            }
            let Some(due) = now.checked_add(*delay) else {
                unrepresentable += 1;
                continue;
            };
            let generation = state.alloc_generation();
            state.entries.insert(
                Arc::clone(&key),
                EntryState {
                    generation,
                    retries: retries + 1,
                    due,
                },
            );
            state.schedule.push(Reverse(ScheduleItem {
                due,
                generation,
                key,
            }));
        }
        state.compact_heap_if_needed();
    }

    if full > 0 {
        telemetry::record_invalidation("queue_full", full, None);
        emit_observer(
            observer,
            &RedisInvalidationEvent::QueueFull { dropped: full },
        );
    }
    if exhausted > 0 {
        telemetry::record_invalidation("retry_exhausted", exhausted, None);
        emit_observer(
            observer,
            &RedisInvalidationEvent::RetryExhausted { count: exhausted },
        );
    }
    if unrepresentable > 0 {
        telemetry::record_invalidation("retry_deadline_unrepresentable", unrepresentable, None);
        emit_observer(
            observer,
            &RedisInvalidationEvent::RetryDeadlineUnrepresentable {
                count: unrepresentable,
            },
        );
    }
}

/// 复用 `Arc<str>` 引用计数实现 `AsRef<[u8]>` 的零拷贝键包装，避免跨 `.await` 借用 `batch`。
struct KeyBytes(Arc<str>);

impl AsRef<[u8]> for KeyBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// 观察后台 worker 任务退出并在析构时发出固定脱敏事件。
struct WorkerExit {
    /// 锁外事件观察回调。
    observer: Option<InvalidationObserver>,
}

impl Drop for WorkerExit {
    fn drop(&mut self) {
        telemetry::record_invalidation("worker_stopped", 0, None);
        emit_observer(&self.observer, &RedisInvalidationEvent::WorkerStopped);
    }
}
