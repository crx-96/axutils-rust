//! 双缓冲零重分配流式分块传输与共享预算状态机。
//!
//! 同步 [`transfer`] / [`copy_file_with`] 与异步 [`transfer_async`] / [`copy_file_with_async`]
//! 共享同一套 [`TransferBudgetState`] 预算计数器、双缓冲复用策略及脱敏错误模型：
//! - 处理器按 `(&[u8], &mut Vec<u8>)` 复用预分配缓冲，稳态传输避免逐块重新分配；
//! - 异步管线移除循环内每块 `flush().await`，仅在全部块写入完毕后执行单次 `flush`；
//! - [`FsTransferOptions`] 内部字段私有化，经由带校验的构造/修改方法防止绕过范围约束。

use std::{
    error::Error,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[cfg(feature = "async")]
use std::future::Future;

#[cfg(feature = "async")]
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use axutils_core::{
    error::{ErrorCategory, ErrorMeta},
    secret::REDACTED_PLACEHOLDER,
};

use crate::error::FsError;

#[cfg(feature = "async")]
use crate::async_ops::current_runtime;

/// 流式分块传输操作在底层错误中的稳定标识。
const OP_COPY_FILE_WITH: &str = "copy_file_with";

/// 流式传输允许的最小分块字节数（1 KiB）。
pub const MIN_CHUNK_SIZE: usize = 1024;

/// 流式传输默认分块字节数（64 KiB）。
pub const DEFAULT_CHUNK_SIZE: usize = 64 * 1024;

/// 流式传输允许的最大分块字节数（16 MiB）。
pub const MAX_CHUNK_SIZE: usize = 16 * 1024 * 1024;

/// 流式分块传输配置（私有字段防绕过校验）。
///
/// `chunk_size` 表示处理器每次收到的最大输入块大小，允许范围为 [`MIN_CHUNK_SIZE`]（1 KiB）
/// 到 [`MAX_CHUNK_SIZE`]（16 MiB），默认值为 [`DEFAULT_CHUNK_SIZE`]（64 KiB）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FsTransferOptions {
    /// 每个输入块的目标最大字节数，始终保证位于合法区间内。
    chunk_size: usize,
    /// 可选的累计输出字节上限；超限块在写入目标前被拒绝。
    max_output_bytes: Option<u64>,
}

impl Default for FsTransferOptions {
    /// 返回默认 64 KiB 分块且无输出上限的传输配置。
    fn default() -> Self {
        Self {
            chunk_size: DEFAULT_CHUNK_SIZE,
            max_output_bytes: None,
        }
    }
}

impl FsTransferOptions {
    /// 创建默认传输配置（64 KiB 分块、无输出上限）。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            chunk_size: DEFAULT_CHUNK_SIZE,
            max_output_bytes: None,
        }
    }

    /// 设置分块字节数并立即校验范围 `[MIN_CHUNK_SIZE, MAX_CHUNK_SIZE]`。
    pub fn with_chunk_size(mut self, chunk_size: usize) -> Result<Self, FsError> {
        if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&chunk_size) {
            return Err(FsError::InvalidConfig {
                field: "chunk_size",
            });
        }
        self.chunk_size = chunk_size;
        Ok(self)
    }

    /// 设置可选的累计输出字节上限；`None` 表示不限制输出总量。
    #[must_use]
    pub const fn with_max_output_bytes(mut self, max_output_bytes: Option<u64>) -> Self {
        self.max_output_bytes = max_output_bytes;
        self
    }

    /// 返回当前生效的分块字节数。
    #[must_use]
    pub const fn chunk_size(&self) -> usize {
        self.chunk_size
    }

    /// 返回当前生效的累计输出字节上限。
    #[must_use]
    pub const fn max_output_bytes(&self) -> Option<u64> {
        self.max_output_bytes
    }

    /// 计算输出缓冲区允许保留的最大复用容量（`2 * chunk_size`），防止偶发大块长期占内存。
    const fn max_reusable_capacity(&self) -> usize {
        self.chunk_size.saturating_mul(2)
    }
}

/// 流式传输成功后的统计信息。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FsTransferStats {
    /// 从源流实际读出的总字节数。
    pub input_bytes: u64,
    /// 实际写入目标流的总字节数。
    pub output_bytes: u64,
    /// 处理器成功处理且对应输出已写入的块数量。
    pub chunks: u64,
}

/// 同步与异步流式传输共用的预算与统计状态机。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TransferBudgetState {
    /// 已成功提交写入的累计统计。
    stats: FsTransferStats,
    /// 可选的累计输出字节上限。
    max_output_bytes: Option<u64>,
}

/// 单块传输校验通过后的待提交统计快照，仅在实际写入完成后提交。
#[derive(Clone, Copy, Debug)]
struct PendingChunkCommit {
    /// 本块提交后的累计输入字节数。
    next_input: u64,
    /// 本块提交后的累计输出字节数。
    next_output: u64,
    /// 本块提交后的累计块数。
    next_chunks: u64,
}

impl TransferBudgetState {
    /// 根据配置创建初始预算状态。
    const fn new(max_output_bytes: Option<u64>) -> Self {
        Self {
            stats: FsTransferStats {
                input_bytes: 0,
                output_bytes: 0,
                chunks: 0,
            },
            max_output_bytes,
        }
    }

    /// 预校验当前块的输入长度、输出长度、累计输出上限及块计数溢出，不修改已提交统计。
    fn preview_chunk<E>(
        &self,
        input_len: usize,
        output_len: usize,
    ) -> Result<PendingChunkCommit, FsTransferError<E>> {
        let next_input = next_input_bytes(self.stats.input_bytes, input_len)?;
        let next_output =
            next_output_bytes(self.stats.output_bytes, output_len, self.max_output_bytes)?;
        let next_chunks = next_chunks(self.stats.chunks)?;
        Ok(PendingChunkCommit {
            next_input,
            next_output,
            next_chunks,
        })
    }

    /// 在目标写入完成后提交单块统计。
    fn commit(&mut self, pending: PendingChunkCommit) {
        self.stats.input_bytes = pending.next_input;
        self.stats.output_bytes = pending.next_output;
        self.stats.chunks = pending.next_chunks;
    }

    /// 返回最终累计统计。
    const fn finish(self) -> FsTransferStats {
        self.stats
    }
}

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

/// 同步双缓冲文件块处理器。
///
/// 管线每轮复用预分配的输入切片 `input` 与输出缓冲 `output`（调用前已清空并保留容量），
/// 使处理器在稳态下实现零重分配流式转换。
pub trait FsChunkProcessor {
    /// 处理器错误类型；不要求实现 `Display`、`Clone` 或 `Eq`。
    type Error;

    /// 处理一个只读输入块并将结果写入复用输出缓冲 `output`。
    fn process(&mut self, input: &[u8], output: &mut Vec<u8>) -> Result<(), Self::Error>;
}

impl<C: FsChunkProcessor + ?Sized> FsChunkProcessor for &mut C {
    type Error = C::Error;

    /// 委托给被引用的同步块处理器，便于调用方在传输完成后继续读取处理器内部状态。
    fn process(&mut self, input: &[u8], output: &mut Vec<u8>) -> Result<(), Self::Error> {
        (**self).process(input, output)
    }
}

/// 异步双缓冲文件块处理器。
///
/// 返回的关联 future 必须满足 `Send`，以便在多线程 Tokio 运行时上安全调度。
#[cfg(feature = "async")]
pub trait FsAsyncChunkProcessor {
    /// 处理器错误类型；不要求实现 `Display`、`Clone` 或 `Eq`。
    type Error;

    /// 异步处理只读输入块并将结果写入复用输出缓冲 `output`。
    fn process<'a>(
        &'a mut self,
        input: &'a [u8],
        output: &'a mut Vec<u8>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'a;
}

#[cfg(feature = "async")]
impl<C: FsAsyncChunkProcessor + Send + ?Sized> FsAsyncChunkProcessor for &mut C {
    type Error = C::Error;

    /// 委托给被引用的异步块处理器。
    fn process<'a>(
        &'a mut self,
        input: &'a [u8],
        output: &'a mut Vec<u8>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'a {
        (**self).process(input, output)
    }
}

/// 在任意同步读写流上执行双缓冲零重分配分块传输，仅在结束时单次 `flush`。
pub fn transfer<R, W, C>(
    reader: &mut R,
    writer: &mut W,
    options: FsTransferOptions,
    processor: C,
) -> Result<FsTransferStats, FsTransferError<C::Error>>
where
    R: Read,
    W: Write,
    C: FsChunkProcessor,
{
    transfer_with_paths(
        reader,
        writer,
        Path::new(""),
        Path::new(""),
        options,
        processor,
    )
}

/// 同步按块读取普通源文件，经双缓冲处理器转换后流式写入目标文件。
///
/// 预检拒绝同词法路径以及目录/符号链接等非普通文件（允许目标不存在）；目标文件将被创建或
/// 截断，错误发生时可能保留已写入的前序块内容。
pub fn copy_file_with<P, Q, C>(
    source: P,
    destination: Q,
    options: FsTransferOptions,
    processor: C,
) -> Result<FsTransferStats, FsTransferError<C::Error>>
where
    P: AsRef<Path>,
    Q: AsRef<Path>,
    C: FsChunkProcessor,
{
    let source = source.as_ref();
    let destination = destination.as_ref();
    if source == destination {
        return Err(FsTransferError::SameFile {
            source: source.to_path_buf(),
            destination: destination.to_path_buf(),
        });
    }

    validate_regular_metadata(fs::symlink_metadata(source), source, true, false)?;
    validate_regular_metadata(fs::symlink_metadata(destination), destination, false, true)?;

    let mut source_file = File::open(source).map_err(|error| source_io(source, error))?;
    let mut destination_file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(destination)
        .map_err(|error| destination_io(destination, error))?;

    transfer_with_paths(
        &mut source_file,
        &mut destination_file,
        source,
        destination,
        options,
        processor,
    )
}

/// 同步双缓冲流式核心：固定复用 `read_buf` 与 `write_buf`，并在循环外单次 `flush`。
fn transfer_with_paths<R, W, C>(
    reader: &mut R,
    writer: &mut W,
    source: &Path,
    destination: &Path,
    options: FsTransferOptions,
    mut processor: C,
) -> Result<FsTransferStats, FsTransferError<C::Error>>
where
    R: Read,
    W: Write,
    C: FsChunkProcessor,
{
    let chunk_size = options.chunk_size();
    let max_reusable = options.max_reusable_capacity();
    let mut budget = TransferBudgetState::new(options.max_output_bytes());
    let mut read_buf = vec![0_u8; chunk_size];
    let mut write_buf = Vec::with_capacity(chunk_size);

    loop {
        let filled = read_full_chunk_sync(reader, &mut read_buf)
            .map_err(|error| source_io(source, error))?;
        if filled == 0 {
            break;
        }

        write_buf.clear();
        processor
            .process(&read_buf[..filled], &mut write_buf)
            .map_err(|error| FsTransferError::Processor {
                error,
                source: source.to_path_buf(),
                destination: destination.to_path_buf(),
            })?;

        let pending = budget.preview_chunk(filled, write_buf.len())?;
        if !write_buf.is_empty() {
            writer
                .write_all(&write_buf)
                .map_err(|error| destination_io(destination, error))?;
        }
        budget.commit(pending);

        // 防止偶发超大输出块永久占用过多堆内存，同时保持稳态零重分配。
        if write_buf.capacity() > max_reusable {
            write_buf.clear();
            write_buf.shrink_to(chunk_size);
        }
    }

    writer
        .flush()
        .map_err(|error| destination_io(destination, error))?;
    Ok(budget.finish())
}

/// 在任意 Tokio 异步读写流上执行双缓冲零重分配分块传输。
///
/// 循环内不执行每块 `writer.flush().await`，仅在全部块写入完毕后执行单次 `flush().await`。
#[cfg(feature = "async")]
pub async fn transfer_async<R, W, C>(
    reader: &mut R,
    writer: &mut W,
    options: FsTransferOptions,
    processor: C,
) -> Result<FsTransferStats, FsTransferError<C::Error>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    C: FsAsyncChunkProcessor,
{
    transfer_async_with_paths(
        reader,
        writer,
        Path::new(""),
        Path::new(""),
        options,
        processor,
    )
    .await
}

/// 异步双缓冲通用流核心实现（循环内无 `flush`，仅末尾单次 `flush().await`）。
#[cfg(feature = "async")]
async fn transfer_async_with_paths<R, W, C>(
    reader: &mut R,
    writer: &mut W,
    source: &Path,
    destination: &Path,
    options: FsTransferOptions,
    mut processor: C,
) -> Result<FsTransferStats, FsTransferError<C::Error>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    C: FsAsyncChunkProcessor,
{
    let chunk_size = options.chunk_size();
    let max_reusable = options.max_reusable_capacity();
    let mut budget = TransferBudgetState::new(options.max_output_bytes());
    let mut read_buf = vec![0_u8; chunk_size];
    let mut write_buf = Vec::with_capacity(chunk_size);

    loop {
        let filled = read_full_chunk_async(reader, &mut read_buf)
            .await
            .map_err(|error| source_io(source, error))?;
        if filled == 0 {
            break;
        }

        write_buf.clear();
        processor
            .process(&read_buf[..filled], &mut write_buf)
            .await
            .map_err(|error| FsTransferError::Processor {
                error,
                source: source.to_path_buf(),
                destination: destination.to_path_buf(),
            })?;

        let pending = budget.preview_chunk(filled, write_buf.len())?;
        if !write_buf.is_empty() {
            writer
                .write_all(&write_buf)
                .await
                .map_err(|error| destination_io(destination, error))?;
        }
        budget.commit(pending);

        if write_buf.capacity() > max_reusable {
            write_buf.clear();
            write_buf.shrink_to(chunk_size);
        }
    }

    writer
        .flush()
        .await
        .map_err(|error| destination_io(destination, error))?;
    Ok(budget.finish())
}

/// 异步按块读取普通源文件，经双缓冲异步处理器转换后流式写入目标文件。
///
/// - 预检与文件打开在单次 `spawn_blocking` 中完成，无需启用 `tokio/fs`；
/// - 双缓冲 `read_buf` 与 `write_buf` 在每轮之间移交复用，循环内无额外 `flush` 系统调用，
///   全部块完成后仅在末尾执行单次 `flush`；
/// - 词法同路径检查先于运行时检查执行；无 Tokio 运行时时返回 [`FsTransferError::RuntimeRequired`]。
#[cfg(feature = "async")]
pub fn copy_file_with_async<P, Q, C>(
    source: P,
    destination: Q,
    options: FsTransferOptions,
    mut processor: C,
) -> impl Future<Output = Result<FsTransferStats, FsTransferError<C::Error>>> + Send + 'static
where
    P: AsRef<Path>,
    Q: AsRef<Path>,
    C: FsAsyncChunkProcessor + Send + 'static,
    C::Error: Send + 'static,
{
    let source = source.as_ref().to_path_buf();
    let destination = destination.as_ref().to_path_buf();

    async move {
        if source == destination {
            return Err(FsTransferError::SameFile {
                source,
                destination,
            });
        }
        let handle = current_runtime().map_err(|_| FsTransferError::RuntimeRequired)?;

        // 1. 单次 spawn_blocking 完成源/目标普通文件预检与句柄打开。
        let open_src = source.clone();
        let open_dst = destination.clone();
        let (mut source_file, mut destination_file) = handle
            .spawn_blocking(move || open_transfer_files(&open_src, &open_dst))
            .await
            .map_err(|_| FsTransferError::TaskJoin)??;

        let chunk_size = options.chunk_size();
        let max_reusable = options.max_reusable_capacity();
        let mut budget = TransferBudgetState::new(options.max_output_bytes());
        let mut read_buf = vec![0_u8; chunk_size];
        let mut write_buf = Vec::with_capacity(chunk_size);

        // 2. 串行按块读取 -> 异步处理 -> 预检预算 -> 阻塞写入，循环内不执行 flush。
        loop {
            let (returned_file, returned_buf, read_res) = handle
                .spawn_blocking(move || {
                    let res = read_full_chunk_sync(&mut source_file, &mut read_buf);
                    (source_file, read_buf, res)
                })
                .await
                .map_err(|_| FsTransferError::TaskJoin)?;
            source_file = returned_file;
            read_buf = returned_buf;

            let filled = read_res.map_err(|error| source_io(&source, error))?;
            if filled == 0 {
                break;
            }

            write_buf.clear();
            processor
                .process(&read_buf[..filled], &mut write_buf)
                .await
                .map_err(|error| FsTransferError::Processor {
                    error,
                    source: source.clone(),
                    destination: destination.clone(),
                })?;

            let pending = budget.preview_chunk(filled, write_buf.len())?;
            if !write_buf.is_empty() {
                let (returned_dst, returned_write_buf, write_res) = handle
                    .spawn_blocking(move || {
                        let res = destination_file.write_all(&write_buf);
                        (destination_file, write_buf, res)
                    })
                    .await
                    .map_err(|_| FsTransferError::TaskJoin)?;
                destination_file = returned_dst;
                write_buf = returned_write_buf;
                write_res.map_err(|error| destination_io(&destination, error))?;
            }
            budget.commit(pending);

            if write_buf.capacity() > max_reusable {
                write_buf.clear();
                write_buf.shrink_to(chunk_size);
            }
        }

        // 3. 全部块写完后仅在末尾执行单次 flush。
        let flush_dst = destination.clone();
        handle
            .spawn_blocking(move || destination_file.flush())
            .await
            .map_err(|_| FsTransferError::TaskJoin)?
            .map_err(|error| destination_io(&flush_dst, error))?;

        Ok(budget.finish())
    }
}

/// 在单次阻塞调用中校验源/目标均为普通文件（目标可缺失）并打开句柄。
#[cfg(feature = "async")]
fn open_transfer_files<E>(
    source: &Path,
    destination: &Path,
) -> Result<(File, File), FsTransferError<E>> {
    validate_regular_metadata(fs::symlink_metadata(source), source, true, false)?;
    validate_regular_metadata(fs::symlink_metadata(destination), destination, false, true)?;

    let source_file = File::open(source).map_err(|error| source_io(source, error))?;
    let destination_file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(destination)
        .map_err(|error| destination_io(destination, error))?;
    Ok((source_file, destination_file))
}

/// 同步循环填满缓冲直至 EOF 或装满整块，自动重试 `Interrupted` 并合并短读。
fn read_full_chunk_sync<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// 异步循环填满缓冲直至 EOF 或装满整块，自动重试 `Interrupted` 并合并短读。
#[cfg(feature = "async")]
async fn read_full_chunk_async<R: AsyncRead + Unpin>(
    reader: &mut R,
    buf: &mut [u8],
) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]).await {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// 构造源端脱敏 I/O 传输错误。
fn source_io<E>(path: &Path, error: io::Error) -> FsTransferError<E> {
    FsTransferError::SourceIo {
        error: FsError::Io {
            operation: OP_COPY_FILE_WITH,
            path: path.to_path_buf(),
            kind: error.kind(),
        },
    }
}

/// 构造目标端脱敏 I/O 传输错误。
fn destination_io<E>(path: &Path, error: io::Error) -> FsTransferError<E> {
    FsTransferError::DestinationIo {
        error: FsError::Io {
            operation: OP_COPY_FILE_WITH,
            path: path.to_path_buf(),
            kind: error.kind(),
        },
    }
}

/// 校验流式传输源/目标最终路径项为普通文件，拒绝目录与符号链接。
fn validate_regular_metadata<E>(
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

/// 带溢出保护累加输入字节数。
fn next_input_bytes<E>(current: u64, chunk_len: usize) -> Result<u64, FsTransferError<E>> {
    let chunk_len = u64::try_from(chunk_len).map_err(|_| FsTransferError::InputSizeOverflow)?;
    current
        .checked_add(chunk_len)
        .ok_or(FsTransferError::InputSizeOverflow)
}

/// 带溢出与上限保护累加输出字节数。
fn next_output_bytes<E>(
    current: u64,
    output_len: usize,
    max_output_bytes: Option<u64>,
) -> Result<u64, FsTransferError<E>> {
    let output_len = u64::try_from(output_len).map_err(|_| FsTransferError::OutputSizeOverflow)?;
    let observed = current
        .checked_add(output_len)
        .ok_or(FsTransferError::OutputSizeOverflow)?;
    if let Some(limit) = max_output_bytes
        && observed > limit
    {
        return Err(FsTransferError::OutputLimitExceeded { limit, observed });
    }
    Ok(observed)
}

/// 带溢出保护递增已处理块计数。
fn next_chunks<E>(current: u64) -> Result<u64, FsTransferError<E>> {
    current
        .checked_add(1)
        .ok_or(FsTransferError::ChunkCountOverflow)
}

#[cfg(test)]
mod tests {
    use super::{
        FsTransferError, FsTransferOptions, TransferBudgetState, next_chunks, next_input_bytes,
        next_output_bytes,
    };

    #[test]
    fn checked_counters_distinguish_overflow_and_limit() {
        assert!(matches!(next_input_bytes::<()>(0, 4), Ok(4)));
        assert!(matches!(
            next_input_bytes::<()>(u64::MAX, 1),
            Err(FsTransferError::InputSizeOverflow)
        ));
        assert!(matches!(next_output_bytes::<()>(0, 0, Some(0)), Ok(0)));
        assert!(matches!(
            next_output_bytes::<()>(0, 1, Some(0)),
            Err(FsTransferError::OutputLimitExceeded {
                limit: 0,
                observed: 1
            })
        ));
        assert!(matches!(
            next_output_bytes::<()>(u64::MAX, 1, None),
            Err(FsTransferError::OutputSizeOverflow)
        ));
        assert!(matches!(
            next_chunks::<()>(u64::MAX),
            Err(FsTransferError::ChunkCountOverflow)
        ));

        let mut budget = TransferBudgetState::new(Some(10));
        let p1 = budget.preview_chunk::<()>(4, 6).unwrap();
        budget.commit(p1);
        assert!(matches!(
            budget.preview_chunk::<()>(4, 5),
            Err(FsTransferError::OutputLimitExceeded {
                limit: 10,
                observed: 11
            })
        ));
        let stats = budget.finish();
        assert_eq!(stats.input_bytes, 4);
        assert_eq!(stats.output_bytes, 6);
        assert_eq!(stats.chunks, 1);

        let _ = FsTransferOptions::new();
    }
}
