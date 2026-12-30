//! 调度器配置与任务触发规则。

use std::time::{Duration, SystemTime};

use crate::{error::SchedulerError, schedule};

/// 默认最大活动任务数。
pub(crate) const DEFAULT_MAX_TASKS: usize = 256;

/// 调度器允许配置的最大活动任务数上限。
pub(crate) const MAX_TASKS: usize = 4096;

/// 调度器资源配置（所有字段私有化，防止绕过边界校验）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SchedulerConfig {
    /// 同时保留在调度器注册表中的最大活动任务数（范围 `1..=4096`）。
    max_tasks: usize,
}

impl SchedulerConfig {
    /// 创建并校验调度器配置；`max_tasks` 必须在 `1..=4096`。
    ///
    /// # Errors
    ///
    /// 超出允许范围时返回 [`SchedulerError::InvalidConfig`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_scheduler::SchedulerConfig;
    ///
    /// let config = SchedulerConfig::new(32).unwrap();
    /// assert_eq!(config.max_tasks(), 32);
    /// ```
    pub fn new(max_tasks: usize) -> Result<Self, SchedulerError> {
        let config = Self { max_tasks };
        config.validate()?;
        Ok(config)
    }

    /// 返回当前配置允许的最大活动任务数。
    #[must_use]
    pub const fn max_tasks(&self) -> usize {
        self.max_tasks
    }

    /// 基于当前配置更新并校验 `max_tasks`。
    ///
    /// # Errors
    ///
    /// 超出 `1..=4096` 时返回 [`SchedulerError::InvalidConfig`]。
    pub fn with_max_tasks(mut self, max_tasks: usize) -> Result<Self, SchedulerError> {
        self.max_tasks = max_tasks;
        self.validate()?;
        Ok(self)
    }

    /// 校验配置字段合法性。
    pub(crate) fn validate(&self) -> Result<(), SchedulerError> {
        if !(1..=MAX_TASKS).contains(&self.max_tasks) {
            return Err(SchedulerError::InvalidConfig { field: "max_tasks" });
        }
        Ok(())
    }
}

impl Default for SchedulerConfig {
    /// 返回默认配置（`max_tasks = 256`）。
    fn default() -> Self {
        Self {
            max_tasks: DEFAULT_MAX_TASKS,
        }
    }
}

/// 单个定时任务的触发策略。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TaskSchedule {
    /// 从注册时刻起延迟后异步执行一次；零延迟合法，不可表示的 deadline 在注册时拒绝。
    Once(Duration),
    /// 按 monotonic timer 固定间隔串行执行；零间隔与不可表示的首次 deadline 在注册时拒绝。
    Interval(Duration),
    /// 使用 6 段 POSIX/Vixie cron（秒 分 时 日 月 周）与显式 IANA 时区执行。
    Cron {
        /// 6 段 cron 表达式字符串。
        expression: String,
        /// IANA 时区名称（如 `"Asia/Shanghai"`、`"America/New_York"`）。
        timezone: String,
    },
}

impl TaskSchedule {
    /// 构造一次性任务调度。
    #[must_use]
    pub const fn once(delay: Duration) -> Self {
        Self::Once(delay)
    }

    /// 构造固定间隔任务调度。
    #[must_use]
    pub const fn interval(period: Duration) -> Self {
        Self::Interval(period)
    }

    /// 构造 6 段 cron 任务调度；表达式与时区在注册时校验。
    pub fn cron(expression: impl Into<String>, timezone: impl Into<String>) -> Self {
        Self::Cron {
            expression: expression.into(),
            timezone: timezone.into(),
        }
    }

    /// 在不注册任务也不要求 Tokio runtime 的前提下，纯本地校验当前调度规则合法性。
    ///
    /// - `Once` 校验延迟加当前时间不溢出；
    /// - `Interval` 拒绝零间隔与溢出；
    /// - `Cron` 校验 6 段表达式、IANA 时区合法性并确认存在未来触发时刻。
    ///
    /// # Errors
    ///
    /// 规则非法时返回 [`SchedulerError::InvalidSchedule`]、[`SchedulerError::InvalidCron`] 或
    /// [`SchedulerError::InvalidTimezone`]。
    pub fn validate(&self) -> Result<(), SchedulerError> {
        schedule::validate_ref(self)
    }

    /// 计算相对于给定墙钟基准时刻 `now` 的下一次触发延迟（无需 Tokio runtime）。
    ///
    /// `Once(delay)` 与 `Interval(period)` 经合法性检查后直接返回对应时长；`Cron` 返回自
    /// `now` 起到下次触发点的精确延迟。
    ///
    /// # Errors
    ///
    /// 规则非法或无未来触发时刻时返回对应 [`SchedulerError`]。
    pub fn next_delay_from(&self, now: SystemTime) -> Result<Duration, SchedulerError> {
        schedule::next_delay_from(self, now)
    }
}
