//! 流式分块传输脱敏错误类型（[`FsTransferError`]）及普通文件预检辅助。

use std::{
    error::Error,
    fmt, fs, io,
    path::{Path, PathBuf},
};

use axutils_core::{
    error::{ErrorCategory, ErrorMeta},
    secret::REDACTED_PLACEHOLDER,
};

use crate::error::FsError;

/// 流式分块传输操作在底层错误中的稳定标识。
const OP_COPY_FILE_WITH: &str = "copy_file_with";

/// 流式传输脱敏错误。
///
/// 处理器原始错误 `E` 保留在 [`FsTransferError::Processor`] 中供调用方显式匹配取用；
/// `Display` 与 `Debug` 均对路径和处理器错误做脱敏处理，`Error::source` 仅向下暴露已脱敏的
/// [`FsError`]，绝不自动泄露调用方未脱敏的外部错误文本。
#[non_exhaustive]
pub enum FsTransferError<E> {
    /// 打开或读取源文件/流失败。
    SourceIo {
        /// 已脱敏的底层文件系统错误。
        error: FsError,
    },
    /// 创建、截断、写入或刷新目标文件/流失败。
    DestinationIo {
        /// 已脱敏的底层文件系统错误。
        error: FsError,
    },
    /// 用户处理器返回错误；目标可能已包含前序块的部分输出。
    Processor {
        /// 处理器返回的原始错误。
        error: E,
        /// 源路径（流模式下可能为空路径）。
        source: PathBuf,
        /// 目标路径（流模式下可能为空路径）。
        destination: PathBuf,
    },
    /// 当前块会导致累计输出超过预设上限，该块未写入目标。
    OutputLimitExceeded {
        /// 生效的累计输出上限。
        limit: u64,
        /// 当前块被拒绝前计算出的累计输出字节数。
        observed: u64,
    },
    /// 累计输出字节数超过 `u64` 表示范围。
    OutputSizeOverflow,
    /// 累计输入字节数超过 `u64` 表示范围。
    InputSizeOverflow,
    /// 累计块计数超过 `u64` 表示范围。
    ChunkCountOverflow,
    /// 源与目标词法路径相同；不执行 canonicalize 或硬链接别名探测。
    SameFile {
        /// 源路径。
        source: PathBuf,
        /// 目标路径。
        destination: PathBuf,
    },
    /// 异步文件传输入口首次轮询时不存在活跃 Tokio 运行时。
    RuntimeRequired,
    /// 后台阻塞读写任务异常中止或 panic。
    TaskJoin,
}

impl<E> fmt::Display for FsTransferError<E> {
    /// 输出脱敏的传输错误分类说明，不泄露路径或处理器明文错误。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceIo { error } => write!(formatter, "source transfer I/O failed: {error}"),
            Self::DestinationIo { error } => {
                write!(formatter, "destination transfer I/O failed: {error}")
            }
            Self::Processor { .. } => formatter.write_str("file transfer chunk processor failed"),
            Self::OutputLimitExceeded { limit, observed } => write!(
                formatter,
                "file transfer output of {observed} bytes exceeds the {limit}-byte limit"
            ),
            Self::OutputSizeOverflow => formatter.write_str("file transfer output size overflowed"),
            Self::InputSizeOverflow => formatter.write_str("file transfer input size overflowed"),
            Self::ChunkCountOverflow => formatter.write_str("file transfer chunk count overflowed"),
            Self::SameFile { .. } => {
                formatter.write_str("file transfer source and destination are the same path")
            }
            Self::RuntimeRequired => formatter.write_str("a Tokio runtime is required"),
            Self::TaskJoin => {
                formatter.write_str("blocking file transfer task terminated unexpectedly")
            }
        }
    }
}

impl<E> fmt::Debug for FsTransferError<E> {
    /// 调试输出隐藏源/目标路径与未脱敏处理器错误细节。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceIo { error } => formatter
                .debug_struct("SourceIo")
                .field("error", error)
                .finish(),
            Self::DestinationIo { error } => formatter
                .debug_struct("DestinationIo")
                .field("error", error)
                .finish(),
            Self::Processor { .. } => formatter
                .debug_struct("Processor")
                .field("error", &REDACTED_PLACEHOLDER)
                .field("source", &REDACTED_PLACEHOLDER)
                .field("destination", &REDACTED_PLACEHOLDER)
                .finish(),
            Self::OutputLimitExceeded { limit, observed } => formatter
                .debug_struct("OutputLimitExceeded")
                .field("limit", limit)
                .field("observed", observed)
                .finish(),
            Self::OutputSizeOverflow => formatter.write_str("OutputSizeOverflow"),
            Self::InputSizeOverflow => formatter.write_str("InputSizeOverflow"),
            Self::ChunkCountOverflow => formatter.write_str("ChunkCountOverflow"),
            Self::SameFile { .. } => formatter
                .debug_struct("SameFile")
                .field("source", &REDACTED_PLACEHOLDER)
                .field("destination", &REDACTED_PLACEHOLDER)
                .finish(),
            Self::RuntimeRequired => formatter.write_str("RuntimeRequired"),
            Self::TaskJoin => formatter.write_str("TaskJoin"),
        }
    }
}

impl<E> Error for FsTransferError<E>
where
    E: Error + 'static,
{
    /// 仅向下返回已脱敏的 [`FsError`]，避免错误链自动打印未脱敏的外部处理器错误。
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::SourceIo { error } | Self::DestinationIo { error } => Some(error),
            _ => None,
        }
    }
}

impl<E> ErrorMeta for FsTransferError<E>
where
    E: Error + Send + Sync + 'static,
{
    /// 将流式传输错误映射为统一高层 [`ErrorCategory`]。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::SourceIo { error } | Self::DestinationIo { error } => error.category(),
            Self::Processor { .. } => ErrorCategory::Codec,
            Self::OutputLimitExceeded { .. }
            | Self::OutputSizeOverflow
            | Self::InputSizeOverflow
            | Self::ChunkCountOverflow
            | Self::SameFile { .. } => ErrorCategory::InvalidInput,
            Self::RuntimeRequired => ErrorCategory::Config,
            Self::TaskJoin => ErrorCategory::Internal,
        }
    }

    /// 返回稳定脱敏错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::SourceIo { .. } => "fs_transfer_source_io",
            Self::DestinationIo { .. } => "fs_transfer_destination_io",
            Self::Processor { .. } => "fs_transfer_processor",
            Self::OutputLimitExceeded { .. } => "fs_transfer_output_limit_exceeded",
            Self::OutputSizeOverflow => "fs_transfer_output_size_overflow",
            Self::InputSizeOverflow => "fs_transfer_input_size_overflow",
            Self::ChunkCountOverflow => "fs_transfer_chunk_count_overflow",
            Self::SameFile { .. } => "fs_transfer_same_file",
            Self::RuntimeRequired => "fs_transfer_runtime_required",
            Self::TaskJoin => "fs_transfer_task_join",
        }
    }

    /// 仅当底层源/目标 I/O 具备可重试语义时返回 `true`。
    fn is_retryable(&self) -> bool {
        match self {
            Self::SourceIo { error } | Self::DestinationIo { error } => error.is_retryable(),
            _ => false,
        }
    }
}

/// 构造源端脱敏 I/O 传输错误。
pub(super) fn source_io<E>(path: &Path, error: io::Error) -> FsTransferError<E> {
    FsTransferError::SourceIo {
        error: FsError::Io {
            operation: OP_COPY_FILE_WITH,
            path: path.to_path_buf(),
            kind: error.kind(),
        },
    }
}

/// 构造目标端脱敏 I/O 传输错误。
pub(super) fn destination_io<E>(path: &Path, error: io::Error) -> FsTransferError<E> {
    FsTransferError::DestinationIo {
        error: FsError::Io {
            operation: OP_COPY_FILE_WITH,
            path: path.to_path_buf(),
            kind: error.kind(),
        },
    }
}

/// 校验流式传输源/目标最终路径项为普通文件，拒绝目录与符号链接。
pub(super) fn validate_regular_metadata<E>(
    metadata: io::Result<fs::Metadata>,
    path: &Path,
    is_source: bool,
    allow_missing: bool,
) -> Result<(), FsTransferError<E>> {
    match metadata {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) if is_source => Err(FsTransferError::SourceIo {
            error: FsError::UnsupportedEntry {
                operation: OP_COPY_FILE_WITH,
                path: path.to_path_buf(),
            },
        }),
        Ok(_) => Err(FsTransferError::DestinationIo {
            error: FsError::UnsupportedEntry {
                operation: OP_COPY_FILE_WITH,
                path: path.to_path_buf(),
            },
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound && allow_missing => Ok(()),
        Err(error) if is_source => Err(source_io(path, error)),
        Err(error) => Err(destination_io(path, error)),
    }
}
