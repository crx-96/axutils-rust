use std::{fmt, io};
use tokio::task::JoinError;
/// Tokio facade 的稳定、脱敏错误分类。
///
/// # Examples
/// ```rust
/// # use axutils::tokio::*;
/// # use axutils::tokio::*;
/// # use axutils::utils::TokioUtils;
/// # #[cfg(feature="tokio")] {
/// assert!(matches!(TokioUtils::try_current_handle(), Err(TokioError::RuntimeRequired)));
/// # }
/// ```
#[non_exhaustive]
pub enum TokioError {
    /// 有限配置字段非法。
    InvalidConfig {
        /// 稳定字段名。
        field: &'static str,
    },
    /// 当前线程不在 runtime context 中。
    RuntimeRequired,
    /// 拒绝在现有 runtime context 内创建第二个 runtime。
    NestedRuntime,
    /// Tokio runtime builder 返回 I/O 错误。
    RuntimeBuild(io::Error),
    /// JoinHandle 报告任务 panic 或取消。
    Join(JoinError),
    /// future 等待超时。
    Timeout,
    /// 操作系统信号注册或等待失败。
    Signal(io::Error),
    /// 任务组关闭后拒绝登记。
    TaskGroupClosed,
    /// 任务组未在 grace 内清空。
    TaskGroupShutdownTimeout {
        /// 超时点的观测数量。
        remaining_tasks: usize,
    },
}
impl fmt::Debug for TokioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { field } => f
                .debug_struct("InvalidConfig")
                .field("field", field)
                .finish(),
            Self::RuntimeRequired => f.write_str("RuntimeRequired"),
            Self::NestedRuntime => f.write_str("NestedRuntime"),
            Self::RuntimeBuild(_) => f.write_str("RuntimeBuild(<redacted>)"),
            Self::Join(_) => f.write_str("Join(<redacted>)"),
            Self::Timeout => f.write_str("Timeout"),
            Self::Signal(_) => f.write_str("Signal(<redacted>)"),
            Self::TaskGroupClosed => f.write_str("TaskGroupClosed"),
            Self::TaskGroupShutdownTimeout { remaining_tasks } => f
                .debug_struct("TaskGroupShutdownTimeout")
                .field("remaining_tasks", remaining_tasks)
                .finish(),
        }
    }
}
impl fmt::Display for TokioError {
    /// 以稳定、脱敏的英文短语输出错误原因，不暴露底层 I/O 或任务 panic 原始消息。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { field } => write!(f, "invalid Tokio configuration: {field}"),
            Self::RuntimeRequired => {
                f.write_str("current thread is not in a Tokio runtime context")
            }
            Self::NestedRuntime => f.write_str(
                "cannot create or run another Tokio runtime inside an existing runtime context",
            ),
            Self::RuntimeBuild(_) => f.write_str("failed to build Tokio runtime"),
            Self::Join(_) => f.write_str("Tokio task join failed"),
            Self::Timeout => f.write_str("operation timed out"),
            Self::Signal(_) => f.write_str("OS shutdown signal handling failed"),
            Self::TaskGroupClosed => f.write_str("Tokio task group is already closed"),
            Self::TaskGroupShutdownTimeout { remaining_tasks } => {
                write!(
                    f,
                    "Tokio task group shutdown timed out with {remaining_tasks} remaining tasks"
                )
            }
        }
    }
}
impl std::error::Error for TokioError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::RuntimeBuild(e) => Some(e),
            Self::Join(e) => Some(e),
            Self::Signal(e) => Some(e),
            _ => None,
        }
    }
}
