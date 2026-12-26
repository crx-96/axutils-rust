//! Tokio runtime 调度器类型与有限构建配置。

use std::time::Duration;

use tokio::runtime::Builder as RuntimeBuilder;

use crate::RtError;

/// 多线程调度器允许配置的 worker 线程数上限。
const MAX_WORKER_THREADS: usize = 1_024;
/// blocking 线程池允许配置的最大线程上限。
const MAX_BLOCKING_THREADS: usize = 4_096;
/// runtime 线程名允许的最大字节长度。
const MAX_THREAD_NAME_BYTES: usize = 64;
/// [`crate::run`] 允许配置的最大关闭等待预算。
const MAX_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(300);

/// Tokio runtime 调度器类型。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RuntimeFlavor {
    /// 多线程 work-stealing 调度器。
    #[default]
    MultiThread,
    /// 仅在调用 `block_on` 的当前线程推进任务的调度器。
    CurrentThread,
}

/// 显式 Tokio runtime 构建配置。
///
/// 构造和 builder 方法均为纯内存校验，不会启动线程或执行 I/O。
#[derive(Clone, Debug)]
pub struct RtConfig {
    /// 选择的调度器类型。
    flavor: RuntimeFlavor,
    /// 多线程调度器显式 worker 数；`None` 使用 Tokio 默认值。
    worker_threads: Option<usize>,
    /// blocking 线程池最大线程数。
    max_blocking_threads: usize,
    /// 可选的 runtime 线程名前缀。
    thread_name: Option<String>,
    /// 是否在支持 I/O 驱动的编译配置（如 `signal` feature）下启用 I/O driver。
    enable_io: bool,
    /// 是否启用 time driver。
    enable_time: bool,
    /// [`crate::run`] 结束时的最大关闭等待预算。
    shutdown_timeout: Duration,
}

impl Default for RtConfig {
    /// 默认使用多线程调度器、512 阻塞线程上限、启用时间驱动与 30 秒关闭预算。
    fn default() -> Self {
        Self {
            flavor: RuntimeFlavor::MultiThread,
            worker_threads: None,
            max_blocking_threads: 512,
            thread_name: Some("axutils-runtime".into()),
            enable_io: true,
            enable_time: true,
            shutdown_timeout: Duration::from_secs(30),
        }
    }
}

impl RtConfig {
    /// 创建默认有限配置，等价于 [`Default::default`]。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 选择调度器类型，不会立即创建 runtime。
    #[must_use]
    pub fn with_flavor(mut self, flavor: RuntimeFlavor) -> Self {
        self.flavor = flavor;
        self
    }

    /// 设置多线程 worker 数量；`None` 表示使用 Tokio 默认，`Some(n)` 须满足 `1..=1024`。
    ///
    /// 若与 [`RuntimeFlavor::CurrentThread`] 组合，将在调用 [`Self::builder`] 时返回错误。
    pub fn with_worker_threads(mut self, worker_threads: Option<usize>) -> Result<Self, RtError> {
        if worker_threads.is_some_and(|n| n == 0 || n > MAX_WORKER_THREADS) {
            return Err(RtError::InvalidConfig {
                field: "worker_threads",
            });
        }
        self.worker_threads = worker_threads;
        Ok(self)
    }

    /// 设置 blocking 线程池最大线程上限，合法范围为 `1..=4096`。
    pub fn with_max_blocking_threads(
        mut self,
        max_blocking_threads: usize,
    ) -> Result<Self, RtError> {
        if !(1..=MAX_BLOCKING_THREADS).contains(&max_blocking_threads) {
            return Err(RtError::InvalidConfig {
                field: "max_blocking_threads",
            });
        }
        self.max_blocking_threads = max_blocking_threads;
        Ok(self)
    }

    /// 设置可选线程名；非空名称长度不得超过 64 字节且不能包含 NUL 字符。
    pub fn with_thread_name(mut self, thread_name: Option<String>) -> Result<Self, RtError> {
        if thread_name
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > MAX_THREAD_NAME_BYTES || s.contains('\0'))
        {
            return Err(RtError::InvalidConfig {
                field: "thread_name",
            });
        }
        self.thread_name = thread_name;
        Ok(self)
    }

    /// 控制是否启用 I/O driver（仅在启用 `signal` 等携带 Tokio I/O 驱动的特性时生效）。
    #[must_use]
    pub fn with_io_enabled(mut self, enabled: bool) -> Self {
        self.enable_io = enabled;
        self
    }

    /// 控制是否启用 time driver；关闭后调用定时器 API 可能会 panic。
    #[must_use]
    pub fn with_time_enabled(mut self, enabled: bool) -> Self {
        self.enable_time = enabled;
        self
    }

    /// 设置 [`crate::run`] 的关闭超时预算，须大于 0 且不超过 300 秒。
    pub fn with_shutdown_timeout(mut self, timeout: Duration) -> Result<Self, RtError> {
        if timeout.is_zero() || timeout > MAX_SHUTDOWN_TIMEOUT {
            return Err(RtError::InvalidConfig {
                field: "shutdown_timeout",
            });
        }
        self.shutdown_timeout = timeout;
        Ok(self)
    }

    /// 返回调度器类型。
    pub fn flavor(&self) -> RuntimeFlavor {
        self.flavor
    }

    /// 返回显式配置的 worker 线程数。
    pub fn worker_threads(&self) -> Option<usize> {
        self.worker_threads
    }

    /// 返回 blocking 线程池上限。
    pub fn max_blocking_threads(&self) -> usize {
        self.max_blocking_threads
    }

    /// 返回可选线程名。
    pub fn thread_name(&self) -> Option<&str> {
        self.thread_name.as_deref()
    }

    /// 返回是否启用 I/O driver。
    pub fn io_enabled(&self) -> bool {
        self.enable_io
    }

    /// 返回是否启用 time driver。
    pub fn time_enabled(&self) -> bool {
        self.enable_time
    }

    /// 返回 runtime 关闭超时预算。
    pub fn shutdown_timeout(&self) -> Duration {
        self.shutdown_timeout
    }

    /// 构造配置完成的原生 [`RuntimeBuilder`]，不会启动任何线程。
    ///
    /// 当 [`RuntimeFlavor::CurrentThread`] 与显式 `worker_threads` 组合时返回
    /// `RtError::InvalidConfig { field: "worker_threads" }`。
    pub fn builder(&self) -> Result<RuntimeBuilder, RtError> {
        if self.flavor == RuntimeFlavor::CurrentThread && self.worker_threads.is_some() {
            return Err(RtError::InvalidConfig {
                field: "worker_threads",
            });
        }
        let mut builder = match self.flavor {
            RuntimeFlavor::MultiThread => RuntimeBuilder::new_multi_thread(),
            RuntimeFlavor::CurrentThread => RuntimeBuilder::new_current_thread(),
        };
        if let Some(worker_threads) = self.worker_threads {
            builder.worker_threads(worker_threads);
        }
        builder.max_blocking_threads(self.max_blocking_threads);
        if let Some(thread_name) = &self.thread_name {
            builder.thread_name(thread_name);
        }
        #[cfg(feature = "signal")]
        if self.enable_io {
            builder.enable_io();
        }
        if self.enable_time {
            builder.enable_time();
        }
        Ok(builder)
    }
}
