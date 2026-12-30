//! `axutils-scheduler`：基于 Tokio timer 与 `jiff` IANA 时区的有界定时调度器。
//!
//! 4.0 变更要点：
//!
//! - 彻底废除 `SchedulerUtils` 空壳与裸 `OnceLock`，启用 `global` feature 时通过
//!   `global` 返回 [`axutils_core::cell::GlobalCell<Scheduler>`]；
//! - Cron 时区与 DST 跳变（gap）/ 回拨折叠（fold）全面迁移至 `jiff`（含 `tzdb-bundle-always`）
//!   与关闭默认 `chrono` 的 `croner`，零 `chrono` / `chrono-tz` 依赖；
//! - 私有化 [`SchedulerConfig`] 全部字段防绕过校验；
//! - 缓存已探测具备 time driver 的 `tokio::runtime::Id`；
//! - [`Scheduler::cancel`] 返回诚实 `bool`，[`Scheduler::shutdown`] 返回 `()`，并新增
//!   [`Scheduler::shutdown_graceful`] 等待活跃任务在超时预算内完成清理；
//! - [`SchedulerError`] 实现 [`axutils_core::error::ErrorMeta`]，全链路脱敏。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

mod config;
mod cron;
mod error;
#[cfg(feature = "global")]
mod global;
mod schedule;
mod task;

use std::{fmt, future::Future, io, sync::Arc, time::Duration};

#[cfg(feature = "tracing")]
use axutils_core::telemetry::{maybe_start_timer, record_operation_event};
use tokio::runtime::{Builder, Runtime};

pub use config::{SchedulerConfig, TaskSchedule};
pub use error::SchedulerError;
#[cfg(feature = "global")]
#[cfg_attr(docsrs, doc(cfg(feature = "global")))]
pub use global::global;
pub use task::TaskId;

use task::Shared;

/// 拥有独立生命周期的有界 Tokio 定时调度器。
///
/// 同一任务的 callback 严格串行执行；[`Self::cancel`] 与 [`Self::shutdown`] 是非阻塞取消请求；
/// 需要等待运行中任务完成析构清理时请调用 [`Self::shutdown_graceful`]。实例丢弃时会触发
/// 非阻塞关闭并取消全部活动任务。
pub struct Scheduler {
    /// 共享有界注册表；后台任务仅持 `Weak` 清理引用，不延长实例生命周期。
    shared: Arc<Shared>,
}

impl fmt::Debug for Scheduler {
    /// 仅输出类型名称，不暴露内部任务状态或回调。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scheduler").finish_non_exhaustive()
    }
}

impl Scheduler {
    /// 校验配置并创建调度器；不会创建 runtime 或后台任务。
    ///
    /// # Errors
    ///
    /// `max_tasks` 不在 `1..=4096` 时返回 [`SchedulerError::InvalidConfig`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_scheduler::{Scheduler, SchedulerConfig};
    ///
    /// let scheduler = Scheduler::new(SchedulerConfig::default()).unwrap();
    /// scheduler.shutdown();
    /// ```
    pub fn new(config: SchedulerConfig) -> Result<Self, SchedulerError> {
        config.validate()?;
        Ok(Self {
            shared: Arc::new(Shared::new(config)),
        })
    }

    /// 使用宿主提供的 `Builder` 启用 time driver 并构建 runtime，在 `run` 作用域内允许本实例注册。
    ///
    /// 适用于同步宿主入口（包括 `panic = "abort"` 构建）。作用域退出时自动撤销显式 runtime 登记。
    ///
    /// # Errors
    ///
    /// 底层 Tokio runtime 构建失败时返回 [`io::Error`]。
    ///
    /// # Panics
    ///
    /// 在异步任务上下文中嵌套 `block_on` 或销毁 runtime 可能触发 Tokio panic。
    pub fn with_time_runtime<T>(
        &self,
        builder: &mut Builder,
        run: impl FnOnce(&Runtime) -> T,
    ) -> io::Result<T> {
        let runtime = builder.enable_time().build()?;
        Ok(self.shared.with_enabled_time(&runtime, run))
    }

    /// 在当前启用了 time driver 的 Tokio runtime 中注册定时任务。
    ///
    /// 注册前依次校验关闭状态、调度参数、runtime 可用性与任务容量上限；任何失败均不保留半注册状态。
    ///
    /// # Errors
    ///
    /// 返回对应的 [`SchedulerError`] 变体。
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use axutils_scheduler::{Scheduler, SchedulerConfig, TaskSchedule};
    ///
    /// let runtime = tokio::runtime::Builder::new_current_thread()
    ///     .enable_time()
    ///     .build()
    ///     .unwrap();
    /// runtime.block_on(async {
    ///     let scheduler = Scheduler::new(SchedulerConfig::default()).unwrap();
    ///     let id = scheduler
    ///         .register(TaskSchedule::once(Duration::from_secs(60)), || async {})
    ///         .unwrap();
    ///     assert!(scheduler.cancel(id));
    /// });
    /// ```
    pub fn register<F, Fut>(
        &self,
        schedule: TaskSchedule,
        callback: F,
    ) -> Result<TaskId, SchedulerError>
    where
        F: Fn() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        #[cfg(feature = "tracing")]
        let started = maybe_start_timer!("axutils::scheduler");
        let result = self.shared.register(schedule, callback);
        #[cfg(feature = "tracing")]
        record_operation_event!("axutils::scheduler", "scheduler_register", &result, started);
        result
    }

    /// 注册带独立首次延迟的固定周期任务（`initial_delay` 可为 `Duration::ZERO` 立即执行首次）。
    ///
    /// 与 [`TaskSchedule::Interval`] 相比允许首轮立即或延后执行，后续仍按 `period` 固定周期串行
    /// 触发并跳过错过 tick；`period` 为零或时间溢出时返回 [`SchedulerError::InvalidSchedule`]。
    ///
    /// # Errors
    ///
    /// 错误分类与 [`Self::register`] 完全一致。
    pub fn register_interval_with_initial_delay<F, Fut>(
        &self,
        initial_delay: Duration,
        period: Duration,
        callback: F,
    ) -> Result<TaskId, SchedulerError>
    where
        F: Fn() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        #[cfg(feature = "tracing")]
        let started = maybe_start_timer!("axutils::scheduler");
        let result =
            self.shared
                .register_interval_with_initial_delay(initial_delay, period, callback);
        #[cfg(feature = "tracing")]
        record_operation_event!("axutils::scheduler", "scheduler_register", &result, started);
        result
    }

    /// 返回当前尚未完成清理的活动任务数量快照。
    #[must_use]
    pub fn active_task_count(&self) -> usize {
        self.shared.active_task_count()
    }

    /// 返回调度器是否已进入永久关闭状态。
    #[must_use]
    pub fn is_shutdown(&self) -> bool {
        self.shared.is_shutdown()
    }

    /// 判断指定 `task_id` 当前是否仍处于活动登记状态。
    #[must_use]
    pub fn is_active(&self, task_id: TaskId) -> bool {
        self.shared.is_active(task_id)
    }

    /// 移除活动任务并发出非阻塞取消请求。
    ///
    /// 其他实例签发的标识、未知、已取消或已完成任务均诚实返回 `false`。
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use axutils_scheduler::{Scheduler, SchedulerConfig, TaskSchedule};
    ///
    /// let runtime = tokio::runtime::Builder::new_current_thread()
    ///     .enable_time()
    ///     .build()
    ///     .unwrap();
    /// runtime.block_on(async {
    ///     let scheduler = Scheduler::new(SchedulerConfig::default()).unwrap();
    ///     let id = scheduler
    ///         .register(TaskSchedule::once(Duration::from_secs(60)), || async {})
    ///         .unwrap();
    ///     assert!(scheduler.cancel(id));
    ///     assert!(!scheduler.cancel(id));
    /// });
    /// ```
    pub fn cancel(&self, task_id: TaskId) -> bool {
        self.shared.cancel(task_id)
    }

    /// 幂等关闭调度器并发出取消全部活动任务的请求，不阻塞等待回调退出。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_scheduler::{Scheduler, SchedulerConfig};
    ///
    /// let scheduler = Scheduler::new(SchedulerConfig::default()).unwrap();
    /// scheduler.shutdown();
    /// scheduler.shutdown();
    /// ```
    pub fn shutdown(&self) {
        self.shared.shutdown();
    }

    /// 幂等关闭调度器并等待全部已启动任务完成清理退出，或达到 `timeout` 上限。
    ///
    /// 返回 `true` 表示全部任务已在超时前完成退出与析构；返回 `false` 表示仍有任务未在预算内结束。
    /// 即使在尚未启动任何任务时调用，也会立即完成关闭并返回 `true`。
    pub async fn shutdown_graceful(&self, timeout: Duration) -> bool {
        #[cfg(feature = "tracing")]
        let started = maybe_start_timer!("axutils::scheduler");
        let drained = self.shared.shutdown_graceful(timeout).await;
        #[cfg(feature = "tracing")]
        {
            let outcome: Result<(), SchedulerError> = if drained {
                Ok(())
            } else {
                Err(SchedulerError::Shutdown)
            };
            record_operation_event!(
                "axutils::scheduler",
                "scheduler_shutdown_graceful",
                &outcome,
                started
            );
        }
        drained
    }
}

impl Drop for Scheduler {
    /// 析构时发出非阻塞关闭请求并取消全部登记任务。
    fn drop(&mut self) {
        self.shared.shutdown();
    }
}
