//! 日志初始化与配置错误定义。

use std::{fmt, io};

/// 日志初始化失败或状态冲突。
///
/// 错误不携带路径、第三方 appender 错误对象、日志正文或其他用户输入。`FileInit` 只保留
/// 标准库的 [`io::ErrorKind`]；文件权限和历史文件 retention 由操作系统与部署环境负责。
///
/// # Examples
///
/// ```
/// use axutils::logging::LogError;
///
/// let error = LogError::InvalidConfig { field: "output" };
/// assert_eq!(error.to_string(), "invalid log configuration field: output");
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LogError {
    /// 配置无效；`field` 只返回固定字段类别，例如 `"output"` 或 `"filter"`。
    InvalidConfig {
        /// 无效配置的固定字段分类，例如 `"output"` 或 `"filter"`；不包含路径、过滤器
        /// 内容或其他配置值。
        ///
        /// 调用方可按这些稳定分类匹配配置错误，但应保留 wildcard 以兼容未来新增分类。
        field: &'static str,
    },
    /// 文件路径没有可用的 UTF-8 basename、为空、为根路径或无法拆出父目录。
    InvalidPath,
    /// 创建目录或初始化 file appender 失败。
    FileInit {
        /// 文件系统初始化失败的 [`io::ErrorKind`] 稳定类别，例如权限或目录不存在；不携带
        /// 路径、系统错误文本或日志内容。
        ///
        /// 调用方可按 `ErrorKind` 选择重试或报告策略，而不应从错误消息解析敏感路径。
        kind: io::ErrorKind,
    },
    /// 本 crate 已成功安装过 subscriber。
    AlreadyInitialized,
    /// 进程中已有其他全局 tracing subscriber。
    GlobalSubscriberAlreadySet,
    /// 初始化锁已因其他线程 panic 而中毒。
    InitializationLockPoisoned,
    /// 全局状态违反了“安装成功后只写入一次”的内部不变量。
    InitializationStateCorrupted,
}

impl fmt::Display for LogError {
    /// 将日志错误格式化为不包含路径或敏感过滤内容的安全描述。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { field } => {
                write!(formatter, "invalid log configuration field: {field}")
            }
            Self::InvalidPath => formatter.write_str("invalid log file path"),
            Self::FileInit { kind } => write!(formatter, "failed to initialize log file: {kind}"),
            Self::AlreadyInitialized => formatter.write_str("LogUtils is already initialized"),
            Self::GlobalSubscriberAlreadySet => {
                formatter.write_str("a global tracing subscriber is already installed")
            }
            Self::InitializationLockPoisoned => {
                formatter.write_str("LogUtils initialization lock is poisoned")
            }
            Self::InitializationStateCorrupted => {
                formatter.write_str("LogUtils initialization state is inconsistent")
            }
        }
    }
}

impl std::error::Error for LogError {}
