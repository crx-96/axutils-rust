//! 单锁 `HashMap + BinaryHeap`（`O(log N)`）有界内存缓存失效队列。
//!
//! 相对旧版 3.x 的核心升级：
//! - 私有化 [`RedisInvalidationConfig`] 全部字段，构造与变更均强制校验时间预算；
//! - 彻底消除双互斥锁嵌套与两遍全表扫描，单把互斥锁保护 `HashMap<Arc<str>, EntryState>`、
//!   最小堆 `BinaryHeap<Reverse<ScheduleItem>>` 与唯一后台 [`TaskGuard`]，实现 `O(log N)` 到期调度；
//! - 复用 [`axutils_rt::spawn_with_guard`] 与 [`axutils_rt::with_timeout`] 管理后台任务生命周期与超时。

use std::{
    cmp::{Ordering, Reverse},
    collections::{BinaryHeap, HashMap, hash_map::Entry},
    fmt,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use axutils_rt::{TaskGuard, spawn_with_guard, with_timeout};
use tokio::{sync::Notify, task, time::Instant};

use crate::{async_client::AsyncRedisClient, error::RedisError, telemetry};

/// Redis 内存失效队列的受校验预算配置（需要 `invalidation` feature）。
///
/// 所有字段均私有化封装，构造或修改超时与退避参数时会立即验证单调时钟可表示性，
/// 杜绝绕过校验导致后台调度溢出。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedisInvalidationConfig {
    /// 待处理不同键的最大数量（不含最多 1 个在途批次）；`0` 表示拒绝所有新键。
    capacity: usize,
    /// 单批最多删除的键数量（归一化为 `>= 1`）。
    batch_items: usize,
    /// 单批键 UTF-8 字节预算（不含 RESP 开销）；首个超大键允许单独成批。
    batch_bytes: usize,
    /// 单批 `DEL` 等待超时上限。
    io_timeout: Duration,
    /// 初次失败及后续每次重试失败的等待退避列表；空列表表示不重试。
    retry_delays: Vec<Duration>,
}

impl RedisInvalidationConfig {
    /// 构造并校验失效队列预算配置（默认不重试，可通过 [`Self::with_retry_delays`] 配置退避）。
    ///
    /// `batch_items` 为 `0` 时自动归一为 `1`，保证队列始终能够推进。
    /// 若 `io_timeout` 在当前单调时钟下不可表示，返回 `RedisError::InvalidConfig { field: "io_timeout" }`。
    pub fn new(
        capacity: usize,
        batch_items: usize,
        batch_bytes: usize,
        io_timeout: Duration,
    ) -> Result<Self, RedisError> {
        validate_duration(io_timeout, "io_timeout")?;
        Ok(Self {
            capacity,
            batch_items: batch_items.max(1),
            batch_bytes,
            io_timeout,
            retry_delays: Vec::new(),
        })
    }

    /// 设置待处理不同键的容量上限（`0` 表示拒绝所有新键）。
    pub fn with_capacity(mut self, capacity: usize) -> Self {
        self.capacity = capacity;
        self
    }

    /// 设置每批最多删除的键数量；`0` 自动归一为 `1`。
    pub fn with_batch_items(mut self, batch_items: usize) -> Self {
        self.batch_items = batch_items.max(1);
        self
    }

    /// 设置每批键字符串的 UTF-8 累计字节预算。
    pub fn with_batch_bytes(mut self, batch_bytes: usize) -> Self {
        self.batch_bytes = batch_bytes;
        self
    }

    /// 设置单批 `DEL` 的超时预算；若单调时钟不可表示则返回配置错误。
    pub fn with_io_timeout(mut self, io_timeout: Duration) -> Result<Self, RedisError> {
        validate_duration(io_timeout, "io_timeout")?;
        self.io_timeout = io_timeout;
        Ok(self)
    }

    /// 设置失败后的重试退避间隔列表；任一间隔在单调时钟下不可表示均返回配置错误。
    pub fn with_retry_delays(
        mut self,
        retry_delays: impl IntoIterator<Item = Duration>,
    ) -> Result<Self, RedisError> {
        let delays: Vec<Duration> = retry_delays.into_iter().collect();
        let now = Instant::now();
        if delays.iter().any(|delay| now.checked_add(*delay).is_none()) {
            return Err(RedisError::invalid_config("retry_delays"));
        }
        self.retry_delays = delays;
        Ok(self)
    }

    /// 返回待处理不同键的容量上限。
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// 返回每批最多删除的键数量（恒 `>= 1`）。
    pub const fn batch_items(&self) -> usize {
        self.batch_items
    }

    /// 返回每批键字符串的 UTF-8 字节预算。
    pub const fn batch_bytes(&self) -> usize {
        self.batch_bytes
    }

    /// 返回单批 `DEL` 的等待超时预算。
    pub const fn io_timeout(&self) -> Duration {
        self.io_timeout
    }

    /// 返回失败重试退避间隔切片。
    pub fn retry_delays(&self) -> &[Duration] {
        &self.retry_delays
    }
}

/// 校验单个时间预算在当前 Tokio 单调时钟下可表示为有效 deadline。
fn validate_duration(duration: Duration, field: &'static str) -> Result<(), RedisError> {
    if Instant::now().checked_add(duration).is_none() {
        return Err(RedisError::invalid_config(field));
    }
    Ok(())
}

/// 单次同步投递的计数与后台 worker 启动反馈；接收不等于远端删除已完成。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[must_use = "检查被拒绝的条目和 worker 启动错误；接收不表示删除已完成"]
pub struct RedisInvalidationEnqueue {
    /// 本次投递被接受的输入项数（含重复键刷新），饱和于 `usize::MAX`。
    pub accepted: usize,
    /// 因容量已满而拒绝的新键数量，饱和于 `usize::MAX`。
    pub rejected: usize,
    /// 需要启动 worker 却缺少 Tokio runtime 时为 `Some(RedisError::RuntimeRequired)`。
    pub worker_error: Option<RedisError>,
}

/// 单个待处理键的当前状态（配合代次号实现 `BinaryHeap` 惰性删除）。
struct EntryState {
    /// 单调递增代次号，用于 `O(1)` 识别并丢弃堆中过期的旧调度条目。
    generation: u64,
    /// 已完成的失败重试次数（初次投递为 `0`）。
    retries: usize,
    /// 允许发往 Redis 删除的最早单调时间戳。
    due: Instant,
}

/// 最小堆中的调度项：按 `(due, generation, key)` 升序弹出最早到期项。
#[derive(Eq, PartialEq)]
struct ScheduleItem {
    /// 计划执行时刻。
    due: Instant,
    /// 写入时刻对应的代次号；与 `HashMap` 中记录不一致时视作已失效条目。
    generation: u64,
    /// 与 `HashMap` 共享引用计数的不可变键字符串，零额外堆复制。
    key: Arc<str>,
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

/// 已取出、脱离容量计数的在途删除批次。
type Batch = Vec<(Arc<str>, usize)>;

/// 单把互斥锁保护的全部队列状态：去重映射、最小堆与唯一后台 worker 句柄。
#[derive(Default)]
struct QueueState {
    /// 当前待处理的最新键状态映射。
    entries: HashMap<Arc<str>, EntryState>,
    /// 按最早到期时间排序的最小堆。
    schedule: BinaryHeap<Reverse<ScheduleItem>>,
    /// 单调递增代次计数器。
    next_generation: u64,
    /// 唯一后台消费任务守卫；仅由外层 [`RedisInvalidationQueue::drop`] 移出并中止。
    worker: Option<TaskGuard<()>>,
    /// 队列外层句柄是否已析构。
    closed: bool,
}

impl QueueState {
    /// 分配下一个单调递增代次号。
    fn alloc_generation(&mut self) -> u64 {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1);
        generation
    }

    /// 当惰性失效条目过多时原地压缩最小堆，保证堆体积始终严格受 `O(capacity)` 约束。
    fn compact_heap_if_needed(&mut self) {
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
struct Shared {
    /// 单一互斥锁保护全部队列状态，彻底消除双锁嵌套。
    state: Mutex<QueueState>,
    /// 唤醒唯一后台 worker 的通知原语（无等待者时保留 1 枚许可）。
    ready: Notify,
}

/// 失效队列对外发射的结构化脱敏事件，供调用方挂载自定义日志级别或指标回调。
///
/// 所有回调均在释放内部队列锁**之后**触发，绝不回显任何缓存键或业务值。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RedisInvalidationEvent {
    /// 队列已达容量上限，新键或重试键被丢弃。
    QueueFull {
        /// 本次被拒绝或丢弃的键数量。
        dropped: usize,
    },
    /// 需要启动后台 worker 却当前缺少 Tokio runtime。
    RuntimeUnavailable,
    /// 惰性客户端提供器暂不可用，当前批次将按退避预算重新入队。
    ClientUnavailable,
    /// 远端批量 `DEL` 执行失败或超时。
    DeleteFailed {
        /// 本次失败批次包含的键数量。
        batch_len: usize,
        /// 已脱敏的 Redis 领域错误分类。
        error: RedisError,
    },
    /// 批次内部分键已耗尽全部重试退避预算，交由远端 TTL 兜底。
    RetryExhausted {
        /// 耗尽重试预算的键数量。
        count: usize,
    },
    /// 退避截止时刻在单调时钟下不可表示，放弃本次重入队。
    RetryDeadlineUnrepresentable {
        /// 受影响的键数量。
        count: usize,
    },
    /// 后台消费 worker 已退出（包括队列析构触发的中止）。
    WorkerStopped,
}

/// 惰性解析异步 Redis 客户端的共享函数对象。
type ClientResolver = Arc<dyn Fn() -> Result<AsyncRedisClient, RedisError> + Send + Sync>;

/// 锁外接收失效队列事件的共享观察回调。
type InvalidationObserver = Arc<dyn Fn(&RedisInvalidationEvent) + Send + Sync>;

/// 若已注册观察器，在锁外发射单条事件。
fn emit_observer(observer: &Option<InvalidationObserver>, event: &RedisInvalidationEvent) {
    if let Some(callback) = observer {
        callback(event);
    }
}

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
                        if len >= self.config.capacity {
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
                    match spawn_with_guard(Self::run(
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

    /// 唯一后台消费者：短锁 `O(log N)` 取批、锁外解析客户端并执行 `DEL`、失败后按剩余预算回队。
    async fn run(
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

            let result = if Instant::now().checked_add(config.io_timeout).is_none() {
                Err(RedisError::invalid_config("io_timeout"))
            } else {
                let keys: Vec<KeyBytes> = batch
                    .iter()
                    .map(|(key, _)| KeyBytes(Arc::clone(key)))
                    .collect();
                match with_timeout(config.io_timeout, client.delete_many(keys)).await {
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

    let mut batch = Vec::with_capacity(config.batch_items.min(state.entries.len()));
    let mut bytes = 0usize;

    while batch.len() < config.batch_items {
        state.discard_stale_top();
        let Some(Reverse(top)) = state.schedule.peek() else {
            break;
        };
        if top.due > now {
            break;
        }
        if !batch.is_empty() && top.key.len() > config.batch_bytes.saturating_sub(bytes) {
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
            let Some(delay) = config.retry_delays.get(retries) else {
                exhausted += 1;
                continue;
            };
            if len >= config.capacity {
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
