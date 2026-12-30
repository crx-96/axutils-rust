//! Axum 服务构造、限额校验与生命周期管理的全链路脱敏错误类型。
//!
//! [`AxumError`] 仅保留稳定字段名与 [`io::ErrorKind`]，不保存原始 `io::Error`、请求头、
//! 路径、正文、本地地址或底层 panic payload；[`Error::source`] 恒返回 `None`。
//! 全局槽初始化状态由 [`axutils_core::cell::GlobalError`] 独立承载，不再混入本枚举。

use std::{error::Error, fmt, io};

use axutils_core::error::{ErrorCategory, ErrorMeta};

/// `axutils-axum` 统一业务错误类型。
///
/// 枚举标注 `#[non_exhaustive]`，后续次版本可扩展新变体而不破坏匹配。
#[non_exhaustive]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AxumError {
    /// 配置字段越界或组合无效（例如零请求体上限、通配符 CORS 与凭据冲突、空路由挂载 matched layer）。
    InvalidConfig {
        /// 稳定配置字段名，不含调用方输入的原始值。
        field: &'static str,
    },
    /// 当前服务正在启动、运行或排空中，拒绝重复启动。
    AlreadyRunning,
    /// 单次运行服务已完成停止，不能再次启动或关闭。
    AlreadyStopped,
    /// 服务运行任务被外部取消、panic 或异常中止，状态不可复用。
    Abandoned,
    /// 当前服务尚未进入运行态，不能触发程序化关闭。
    NotRunning,
    /// 缺少 Tokio 运行时上下文，无法执行网络监听或操作系统信号等待。
    RuntimeRequired,
    /// 本地 TCP listener 绑定、地址查询或服务 I/O 失败，仅保留标准错误种类。
    Io {
        /// 脱敏后的操作系统 I/O 错误分类。
        kind: io::ErrorKind,
    },
    /// 操作系统关闭信号监听注册或等待失败，仅保留标准错误种类。
    Signal {
        /// 脱敏后的信号错误分类。
        kind: io::ErrorKind,
    },
    /// 内部生命周期协调或后台清理任务异常退出，绝不暴露 panic payload。
    BackgroundTask,
    /// 无法从当前 HTTP 请求中提取客户端 IP（例如缺少 `ConnectInfo` 或转发头无效）。
    #[cfg(feature = "governor")]
    #[cfg_attr(docsrs, doc(cfg(feature = "governor")))]
    ClientIpUnavailable,
}

impl fmt::Display for AxumError {
    /// 仅输出固定脱敏描述与字段名/标准错误分类，绝不拼接请求或底层诊断消息。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { field } => write!(f, "invalid Axum configuration: {field}"),
            Self::AlreadyRunning => f.write_str("Axum server is already running"),
            Self::AlreadyStopped => f.write_str("Axum server has already stopped"),
            Self::Abandoned => f.write_str("Axum server future was abandoned"),
            Self::NotRunning => f.write_str("Axum server is not running"),
            Self::RuntimeRequired => f.write_str("Tokio runtime is required for Axum server"),
            Self::Io { kind } => write!(f, "Axum listener I/O failed: {kind:?}"),
            Self::Signal { kind } => write!(f, "shutdown signal registration failed: {kind:?}"),
            Self::BackgroundTask => f.write_str("Axum background task failed"),
            #[cfg(feature = "governor")]
            Self::ClientIpUnavailable => {
                f.write_str("client IP could not be extracted from request")
            }
        }
    }
}

impl Error for AxumError {
    /// 全链路脱敏边界：恒返回 `None`，绝不向外泄露原始 `io::Error` 或第三方底层错误。
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        None
    }
}

impl ErrorMeta for AxumError {
    /// 返回与重试和告警策略对齐的高层错误分类。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::InvalidConfig { .. } | Self::RuntimeRequired => ErrorCategory::Config,
            Self::AlreadyRunning | Self::AlreadyStopped | Self::NotRunning => {
                ErrorCategory::Conflict
            }
            Self::Io { .. } => ErrorCategory::Io,
            #[cfg(feature = "governor")]
            Self::ClientIpUnavailable => ErrorCategory::InvalidInput,
            Self::Signal { .. } | Self::Abandoned | Self::BackgroundTask => ErrorCategory::Internal,
        }
    }

    /// 返回用于日志与指标的稳定小写蛇形脱敏错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidConfig { .. } => "axum_invalid_config",
            Self::AlreadyRunning => "axum_already_running",
            Self::AlreadyStopped => "axum_already_stopped",
            Self::Abandoned => "axum_abandoned",
            Self::NotRunning => "axum_not_running",
            Self::RuntimeRequired => "axum_runtime_required",
            Self::Io { .. } => "axum_io_error",
            Self::Signal { .. } => "axum_signal_error",
            Self::BackgroundTask => "axum_background_task",
            #[cfg(feature = "governor")]
            Self::ClientIpUnavailable => "axum_client_ip_unavailable",
        }
    }

    /// 服务生命周期与配置错误默认不可自动重试。
    fn is_retryable(&self) -> bool {
        false
    }
}

impl From<io::Error> for AxumError {
    /// 将本地 I/O 错误脱敏为仅保留 [`io::ErrorKind`] 的 [`AxumError::Io`]。
    fn from(value: io::Error) -> Self {
        Self::Io { kind: value.kind() }
    }
}
