//! 双缓冲零重分配流式分块传输与共享预算状态机。
//!
//! 同步 [`transfer`] / [`copy_file_with`] 与异步 [`transfer_async`] / [`copy_file_with_async`]
//! 共享同一套 [`TransferBudgetState`] 预算计数器、双缓冲复用策略及脱敏错误模型：
//! - 处理器按 `(&[u8], &mut Vec<u8>)` 复用预分配缓冲，稳态传输避免逐块重新分配；
//! - 异步管线移除循环内每块 `flush().await`，仅在全部块写入完毕后执行单次 `flush`；
//! - [`FsTransferOptions`] 内部字段私有化，经由带校验的构造/修改方法防止绕过范围约束。

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

#[cfg(feature = "async")]
mod async_transfer;
mod error;
mod options;

#[cfg(feature = "async")]
pub use async_transfer::{FsAsyncChunkProcessor, copy_file_with_async, transfer_async};
pub use error::FsTransferError;
pub use options::{
    DEFAULT_CHUNK_SIZE, FsTransferOptions, FsTransferStats, MAX_CHUNK_SIZE, MIN_CHUNK_SIZE,
};

use error::{destination_io, source_io, validate_regular_metadata};
use options::TransferBudgetState;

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
