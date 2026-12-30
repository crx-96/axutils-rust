//! 内存缓存失效队列的受校验预算配置、投递回执与锁外结构化脱敏事件定义。

use std::time::Duration;

use tokio::time::Instant;

use crate::error::RedisError;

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
