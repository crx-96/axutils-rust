//! 调度器统一脱敏错误类型。
//!
//! 全局槽生命周期状态由 [`axutils_core::cell::GlobalError`] 独立承载，本枚举不含
//! `NotInitialized` / `AlreadyInitialized` 变体，且不回显 cron 表达式、时区名或回调细节。

use std::{error::Error, fmt};

use axutils_core::error::{ErrorCategory, ErrorMeta};

/// 调度器配置、校验、注册与关闭错误。
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SchedulerError {
    /// 配置字段超出有效范围。
    InvalidConfig {
        /// 触发校验失败的静态配置字段名（当前为 `"max_tasks"`）。
        field: &'static str,
    },
    /// 一次性或固定间隔调度参数无效（如零间隔或时间溢出）。
    InvalidSchedule,
    /// cron 表达式语法不支持或不存在未来有效触发时刻。
    InvalidCron,
    /// IANA 时区名称非法或超长。
    InvalidTimezone,
    /// 当前无可用 Tokio runtime，或无法确认其已启用 time driver。
    RuntimeRequired,
    /// 活动任务数量或任务序号已达上限。
    TaskLimitExceeded,
    /// 调度器已经关闭，不再接受新任务。
    Shutdown,
}

impl fmt::Display for SchedulerError {
    /// 输出稳定脱敏英文说明，不包含任何运行时业务值。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { field } => {
                write!(f, "invalid scheduler configuration: {field}")
            }
            Self::InvalidSchedule => f.write_str("invalid task schedule"),
            Self::InvalidCron => f.write_str("invalid cron schedule"),
            Self::InvalidTimezone => f.write_str("invalid IANA timezone"),
            Self::RuntimeRequired => {
                f.write_str("a Tokio runtime with an enabled time driver is required")
            }
            Self::TaskLimitExceeded => f.write_str("scheduler task limit exceeded"),
            Self::Shutdown => f.write_str("scheduler is shut down"),
        }
    }
}

impl Error for SchedulerError {}

impl ErrorMeta for SchedulerError {
    /// 将调度器错误映射至统一的脱敏 [`ErrorCategory`]。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::InvalidConfig { .. } => ErrorCategory::Config,
            Self::InvalidSchedule | Self::InvalidCron | Self::InvalidTimezone => {
                ErrorCategory::InvalidInput
            }
            Self::RuntimeRequired | Self::Shutdown => ErrorCategory::Unavailable,
            Self::TaskLimitExceeded => ErrorCategory::RateLimited,
        }
    }

    /// 返回稳定小写蛇形脱敏错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidConfig { .. } => "scheduler_invalid_config",
            Self::InvalidSchedule => "scheduler_invalid_schedule",
            Self::InvalidCron => "scheduler_invalid_cron",
            Self::InvalidTimezone => "scheduler_invalid_timezone",
            Self::RuntimeRequired => "scheduler_runtime_required",
            Self::TaskLimitExceeded => "scheduler_task_limit_exceeded",
            Self::Shutdown => "scheduler_shutdown",
        }
    }

    /// 仅任务容量暂时满额具备可重试语义；关闭、无 runtime 及输入错误均不建议自动重试。
    fn is_retryable(&self) -> bool {
        matches!(self, Self::TaskLimitExceeded)
    }
}
