//! 日志配置与初始化的脱敏错误定义。

use std::{error::Error, fmt, io};

use axutils_core::error::{ErrorCategory, ErrorMeta};

/// 日志配置、路径校验、文件初始化或全局 subscriber 安装失败错误。
///
/// 本枚举全链路脱敏：[`fmt::Display`]、[`fmt::Debug`] 与 [`Error::source`] 均不携带日志
/// 文件路径、过滤指令原文、底层 appender 错误对象或业务日志正文；文件初始化失败仅保留
/// 标准库的 [`io::ErrorKind`] 类别。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub enum LogError {
    /// 配置无效；`field` 为固定字段类别（如 `"output"` 或 `"filter"`）。
    InvalidConfig {
        /// 无效配置对应的稳定字段名，不包含配置原文。
        field: &'static str,
    },
    /// 文件路径为空、为根路径、无法拆出父目录或文件名不是有效 UTF-8。
    InvalidPath,
    /// 创建父目录或初始化滚动文件 appender 失败。
    FileInit {
        /// 文件系统初始化失败的稳定 I/O 错误类别，不含路径或系统错误文本。
        kind: io::ErrorKind,
    },
    /// 进程中已存在全局 `tracing` subscriber，拒绝重复安装。
    GlobalSubscriberAlreadySet,
}

impl fmt::Display for LogError {
    /// 输出不含路径、过滤规则原文或敏感上下文的稳定错误描述。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { field } => {
                write!(formatter, "invalid log configuration field: {field}")
            }
            Self::InvalidPath => formatter.write_str("invalid log file path"),
            Self::FileInit { kind } => write!(formatter, "failed to initialize log file: {kind}"),
            Self::GlobalSubscriberAlreadySet => {
                formatter.write_str("a global tracing subscriber is already installed")
            }
        }
    }
}

impl Error for LogError {}

impl ErrorMeta for LogError {
    /// 返回当前日志错误对应的高层稳定分类。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::InvalidConfig { .. } => ErrorCategory::Config,
            Self::InvalidPath => ErrorCategory::InvalidInput,
            Self::FileInit { .. } => ErrorCategory::Io,
            Self::GlobalSubscriberAlreadySet => ErrorCategory::Conflict,
        }
    }

    /// 返回当前日志错误对应的稳定脱敏错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidConfig { .. } => "log_invalid_config",
            Self::InvalidPath => "log_invalid_path",
            Self::FileInit { .. } => "log_file_init",
            Self::GlobalSubscriberAlreadySet => "log_global_already_set",
        }
    }
}
