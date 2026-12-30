//! 异步双缓冲零重分配流式分块传输实现（基于 Tokio 异步 I/O 与 `spawn_blocking`）。

use std::{
    fs::{self, File, OpenOptions},
    future::Future,
    io::{self, Write},
    path::Path,
};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{
    error::{FsTransferError, destination_io, source_io, validate_regular_metadata},
    options::{FsTransferOptions, FsTransferStats, TransferBudgetState},
    read_full_chunk_sync,
};
use crate::async_ops::current_runtime;

/// 异步双缓冲文件块处理器。
///
/// 返回的关联 future 必须满足 `Send`，以便在多线程 Tokio 运行时上安全调度。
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

/// 在任意 Tokio 异步读写流上执行双缓冲零重分配分块传输。
///
/// 循环内不执行每块 `writer.flush().await`，仅在全部块写入完毕后执行单次 `flush().await`。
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

/// 异步循环填满缓冲直至 EOF 或装满整块，自动重试 `Interrupted` 并合并短读。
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
