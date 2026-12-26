//! 文件系统与临时资源操作的脱敏错误模型。

use std::{error::Error, fmt, io, path::PathBuf};

use axutils_core::{
    error::{ErrorCategory, ErrorMeta},
    secret::REDACTED_PLACEHOLDER,
};

/// 文件系统与受控临时资源操作的统一脱敏错误。
///
/// - 结构体变体保留操作名、路径（供程序化检查）、[`io::ErrorKind`] 与限额数值，绝不保存
///   原始操作系统错误文本或非法文件内容字节；
/// - [`fmt::Display`]、[`fmt::Debug`] 与 [`Error::source`] 全链路脱敏，均不输出明文路径或
///   未脱敏底层错误对象；
/// - 枚举标注 `#[non_exhaustive]`，后续次版本可扩展新分类而不破坏调用方匹配。
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FsError {
    /// 单路径文件、目录或临时资源操作发生底层 I/O 失败。
    Io {
        /// 稳定的小写蛇形操作标识（如 `"read_bytes"`、`"create_temp_file"`）。
        operation: &'static str,
        /// 调用方传入的相关路径（仅用于程序化检查，不在格式化输出中泄露）。
        path: PathBuf,
        /// 底层 I/O 错误分类。
        kind: io::ErrorKind,
    },
    /// 双路径移动或复制操作发生底层 I/O 失败。
    PairIo {
        /// 稳定的小写蛇形操作标识（如 `"copy_file"`、`"move_path"`）。
        operation: &'static str,
        /// 源路径。
        source: PathBuf,
        /// 目标路径。
        destination: PathBuf,
        /// 底层 I/O 错误分类。
        kind: io::ErrorKind,
    },
    /// 文件内容不是严格合法的 UTF-8。
    NotUtf8 {
        /// 调用方传入的路径。
        path: PathBuf,
    },
    /// 文件实际读到的字节数超过调用方上限。
    FileTooLarge {
        /// 调用方传入的路径。
        path: PathBuf,
        /// 生效的字节上限。
        limit: usize,
    },
    /// 目录实际观察到的直接子项数量超过调用方上限。
    DirectoryEntriesTooMany {
        /// 调用方传入的目录路径。
        path: PathBuf,
        /// 生效的直接子项上限。
        limit: usize,
    },
    /// 调用方传入的上限值无法安全参与边界计算（如 `usize::MAX` 溢出）。
    InvalidLimit {
        /// 发生溢出的参数名（如 `"max_bytes"` 或 `"max_entries"`）。
        field: &'static str,
    },
    /// 配置项或选项参数不满足校验约束（如临时文件前后缀包含路径分隔符或块大小越界）。
    InvalidConfig {
        /// 无效字段名（如 `"prefix"`、`"suffix"`、`"chunk_size"`）。
        field: &'static str,
    },
    /// 复制或传输预检拒绝了非普通文件路径项（如目录或符号链接）。
    UnsupportedEntry {
        /// 稳定的小写蛇形操作标识。
        operation: &'static str,
        /// 被拒绝的最终路径项。
        path: PathBuf,
    },
    /// 异步入口首次轮询时当前上下文不存在活跃的 Tokio 运行时。
    RuntimeRequired,
    /// 后台阻塞工作任务异常中止或 panic，未返回结果。
    TaskJoin {
        /// 稳定的小写蛇形操作标识。
        operation: &'static str,
    },
}

impl fmt::Display for FsError {
    /// 输出脱敏的错误摘要，不包含任何文件路径、文件内容或底层系统消息。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io {
                operation, kind, ..
            } => write!(
                formatter,
                "filesystem operation `{operation}` failed: {kind}"
            ),
            Self::PairIo {
                operation, kind, ..
            } => write!(
                formatter,
                "filesystem pair operation `{operation}` failed: {kind}"
            ),
            Self::NotUtf8 { .. } => formatter.write_str("file content is not valid UTF-8"),
            Self::FileTooLarge { limit, .. } => {
                write!(formatter, "file exceeds the {limit}-byte limit")
            }
            Self::DirectoryEntriesTooMany { limit, .. } => {
                write!(formatter, "directory exceeds the {limit}-entry limit")
            }
            Self::InvalidLimit { field } => {
                write!(formatter, "invalid filesystem limit `{field}`")
            }
            Self::InvalidConfig { field } => {
                write!(formatter, "invalid filesystem configuration `{field}`")
            }
            Self::UnsupportedEntry { operation, .. } => write!(
                formatter,
                "filesystem operation `{operation}` does not support this entry type"
            ),
            Self::RuntimeRequired => formatter.write_str("a Tokio runtime is required"),
            Self::TaskJoin { operation } => write!(
                formatter,
                "blocking filesystem task `{operation}` terminated unexpectedly"
            ),
        }
    }
}

impl fmt::Debug for FsError {
    /// 调试输出同样对所有路径字段做脱敏占位，防止结构化日志泄露敏感文件路径。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io {
                operation, kind, ..
            } => formatter
                .debug_struct("Io")
                .field("operation", operation)
                .field("path", &REDACTED_PLACEHOLDER)
                .field("kind", kind)
                .finish(),
            Self::PairIo {
                operation, kind, ..
            } => formatter
                .debug_struct("PairIo")
                .field("operation", operation)
                .field("source", &REDACTED_PLACEHOLDER)
                .field("destination", &REDACTED_PLACEHOLDER)
                .field("kind", kind)
                .finish(),
            Self::NotUtf8 { .. } => formatter
                .debug_struct("NotUtf8")
                .field("path", &REDACTED_PLACEHOLDER)
                .finish(),
            Self::FileTooLarge { limit, .. } => formatter
                .debug_struct("FileTooLarge")
                .field("path", &REDACTED_PLACEHOLDER)
                .field("limit", limit)
                .finish(),
            Self::DirectoryEntriesTooMany { limit, .. } => formatter
                .debug_struct("DirectoryEntriesTooMany")
                .field("path", &REDACTED_PLACEHOLDER)
                .field("limit", limit)
                .finish(),
            Self::InvalidLimit { field } => formatter
                .debug_struct("InvalidLimit")
                .field("field", field)
                .finish(),
            Self::InvalidConfig { field } => formatter
                .debug_struct("InvalidConfig")
                .field("field", field)
                .finish(),
            Self::UnsupportedEntry { operation, .. } => formatter
                .debug_struct("UnsupportedEntry")
                .field("operation", operation)
                .field("path", &REDACTED_PLACEHOLDER)
                .finish(),
            Self::RuntimeRequired => formatter.write_str("RuntimeRequired"),
            Self::TaskJoin { operation } => formatter
                .debug_struct("TaskJoin")
                .field("operation", operation)
                .finish(),
        }
    }
}

impl Error for FsError {}

impl ErrorMeta for FsError {
    /// 将文件系统错误映射为统一的 [`ErrorCategory`]。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::Io { kind, .. } | Self::PairIo { kind, .. } => classify_io_kind(*kind),
            Self::NotUtf8 { .. } => ErrorCategory::Codec,
            Self::FileTooLarge { .. }
            | Self::DirectoryEntriesTooMany { .. }
            | Self::InvalidLimit { .. }
            | Self::UnsupportedEntry { .. } => ErrorCategory::InvalidInput,
            Self::InvalidConfig { .. } | Self::RuntimeRequired => ErrorCategory::Config,
            Self::TaskJoin { .. } => ErrorCategory::Internal,
        }
    }

    /// 返回面向可观测性的稳定脱敏错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::Io { .. } => "fs_io",
            Self::PairIo { .. } => "fs_pair_io",
            Self::NotUtf8 { .. } => "fs_not_utf8",
            Self::FileTooLarge { .. } => "fs_file_too_large",
            Self::DirectoryEntriesTooMany { .. } => "fs_directory_entries_too_many",
            Self::InvalidLimit { .. } => "fs_invalid_limit",
            Self::InvalidConfig { .. } => "fs_invalid_config",
            Self::UnsupportedEntry { .. } => "fs_unsupported_entry",
            Self::RuntimeRequired => "fs_runtime_required",
            Self::TaskJoin { .. } => "fs_task_join",
        }
    }

    /// 仅对瞬态中断、超时或临时不可用的 I/O 分类标记可重试。
    fn is_retryable(&self) -> bool {
        match self {
            Self::Io { kind, .. } | Self::PairIo { kind, .. } => matches!(
                kind,
                io::ErrorKind::Interrupted
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::WouldBlock
                    | io::ErrorKind::ResourceBusy
            ),
            _ => false,
        }
    }
}

/// 将标准库 [`io::ErrorKind`] 归类为高层 [`ErrorCategory`]。
fn classify_io_kind(kind: io::ErrorKind) -> ErrorCategory {
    match kind {
        io::ErrorKind::PermissionDenied => ErrorCategory::Auth,
        io::ErrorKind::AlreadyExists | io::ErrorKind::ResourceBusy => ErrorCategory::Conflict,
        io::ErrorKind::TimedOut => ErrorCategory::Timeout,
        io::ErrorKind::InvalidInput => ErrorCategory::InvalidInput,
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock => ErrorCategory::Unavailable,
        _ => ErrorCategory::Io,
    }
}
