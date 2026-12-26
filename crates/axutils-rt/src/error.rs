//! 运行时错误定义与全链路脱敏 [`ErrorMeta`] 实现。

use std::{error::Error, fmt, io};

use axutils_core::error::{ErrorCategory, ErrorMeta};
use tokio::task::JoinError;

/// `axutils-rt` 的稳定、脱敏错误枚举。
///
/// 为防止底层 I/O 错误消息、文件路径或任务 panic 载荷泄漏，[`fmt::Display`]、[`fmt::Debug`]
/// 与 [`Error::source`] 均不暴露 `&io::Error` 或 `&JoinError`；仅保留 [`io::ErrorKind`] 与
/// 布尔状态摘要。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub enum RtError {
    /// 有限配置字段不合法。
    InvalidConfig {
        /// 稳定配置字段名称，不包含配置值原文。
        field: &'static str,
    },
    /// 当前线程未处于 Tokio runtime 上下文中。
    RuntimeRequired,
    /// 拒绝在已有 Tokio runtime 上下文中嵌套创建新 runtime。
    NestedRuntime,
    /// 构建 Tokio runtime 时发生底层 I/O 错误。
    RuntimeBuild {
        /// 脱敏后的标准库 I/O 错误类别。
        kind: io::ErrorKind,
    },
    /// `JoinHandle` 观察到任务取消或 panic。
    Join {
        /// 任务是否因 `abort` 或 runtime 关闭而被取消。
        cancelled: bool,
        /// 任务是否因 panic 异常终止。
        panic: bool,
    },
    /// 异步等待超过调用方设定的超时预算。
    Timeout,
    /// 操作系统关闭信号注册或等待失败。
    Signal {
        /// 脱敏后的标准库 I/O 错误类别。
        kind: io::ErrorKind,
    },
    /// 任务组已关闭，拒绝接纳新任务。
    TaskGroupClosed,
    /// 任务组未能在优雅关闭预算内清空。
    TaskGroupShutdownTimeout {
        /// 超时瞬间观测到的剩余任务数。
        remaining_tasks: usize,
    },
}

impl RtError {
    /// 从原生 [`JoinError`] 提取脱敏状态摘要，丢弃 panic 载荷与任务细节。
    pub fn from_join_error(error: &JoinError) -> Self {
        Self::Join {
            cancelled: error.is_cancelled(),
            panic: error.is_panic(),
        }
    }
}

impl fmt::Display for RtError {
    /// 输出不包含底层 I/O 原文或任务 panic 载荷的稳定英文描述。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { field } => write!(formatter, "invalid runtime config: {field}"),
            Self::RuntimeRequired => {
                formatter.write_str("current thread is not in a Tokio runtime context")
            }
            Self::NestedRuntime => formatter.write_str(
                "cannot create or run another Tokio runtime inside an existing runtime context",
            ),
            Self::RuntimeBuild { kind } => {
                write!(formatter, "failed to build Tokio runtime: {kind}")
            }
            Self::Join {
                cancelled: true, ..
            } => formatter.write_str("Tokio task was cancelled"),
            Self::Join { panic: true, .. } => formatter.write_str("Tokio task panicked"),
            Self::Join { .. } => formatter.write_str("Tokio task join failed"),
            Self::Timeout => formatter.write_str("operation timed out"),
            Self::Signal { kind } => {
                write!(formatter, "OS shutdown signal handling failed: {kind}")
            }
            Self::TaskGroupClosed => formatter.write_str("task group is already closed"),
            Self::TaskGroupShutdownTimeout { remaining_tasks } => {
                write!(
                    formatter,
                    "task group shutdown timed out with {remaining_tasks} remaining tasks"
                )
            }
        }
    }
}

impl Error for RtError {}

impl ErrorMeta for RtError {
    /// 返回当前运行时错误对应的高层稳定分类。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::InvalidConfig { .. } | Self::RuntimeRequired => ErrorCategory::Config,
            Self::NestedRuntime | Self::TaskGroupClosed => ErrorCategory::Conflict,
            Self::RuntimeBuild { .. } | Self::Signal { .. } => ErrorCategory::Io,
            Self::Join { .. } => ErrorCategory::Internal,
            Self::Timeout | Self::TaskGroupShutdownTimeout { .. } => ErrorCategory::Timeout,
        }
    }

    /// 返回当前运行时错误对应的稳定脱敏错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidConfig { .. } => "rt_invalid_config",
            Self::RuntimeRequired => "rt_runtime_required",
            Self::NestedRuntime => "rt_nested_runtime",
            Self::RuntimeBuild { .. } => "rt_runtime_build",
            Self::Join { .. } => "rt_join_failed",
            Self::Timeout => "rt_timeout",
            Self::Signal { .. } => "rt_signal_failed",
            Self::TaskGroupClosed => "rt_task_group_closed",
            Self::TaskGroupShutdownTimeout { .. } => "rt_task_group_shutdown_timeout",
        }
    }
}
