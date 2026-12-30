//! 基于单次 `tokio::task::spawn_blocking` 复合操作的异步文件系统入口。
//!
//! 所有入口均采用“调用即获取参数所有权、首次 poll 校验参数与 Tokio 运行时、单次
//! `spawn_blocking` 整批执行复合同步操作”的设计：
//! - 写接口接收 `impl Into<Vec<u8>>`，传入拥有型 `Vec<u8>` / `String` 时零深拷贝；
//! - 不创建 Tokio 运行时、不调用 `block_on`，无活跃运行时时返回 [`FsError::RuntimeRequired`]；
//! - 复合操作（如 `open + take + utf8` 或 `write_temp + sync + rename`）仅切换一次阻塞线程池。

use std::{
    collections::VecDeque,
    fmt, fs,
    future::Future,
    path::{Path, PathBuf},
};

use axutils_core::secret::REDACTED_PLACEHOLDER;
use tokio::runtime::Handle;

use crate::{
    error::FsError,
    sync_ops::{
        self, OP_APPEND, OP_COPY_FILE, OP_CREATE_DIR, OP_CREATE_DIR_ALL, OP_CREATE_FILE, OP_IS_DIR,
        OP_IS_FILE, OP_LIST_DIR, OP_METADATA, OP_MOVE_PATH, OP_READ_BYTES, OP_READ_TO_STRING,
        OP_REMOVE_DIR, OP_REMOVE_DIR_ALL, OP_REMOVE_FILE, OP_SYMLINK_METADATA, OP_TRY_EXISTS,
        OP_WRITE, OP_WRITE_ATOMIC, io_error, read_budget, validate_copy_paths,
        validate_max_entries,
    },
    walk::{self, FsWalkOptions, OP_COPY_FILE_ATOMIC, OP_READ_BYTES_RANGE, OP_WALK_DIR},
};

/// `read_dir_async` 默认单批读取条目上限。
const DEFAULT_READ_DIR_BATCH_SIZE: usize = 64;
/// `read_dir_async_with_batch` 允许的最大单批读取条目数，防止误配引发内存峰值。
const MAX_READ_DIR_BATCH_SIZE: usize = 64 * 1024;
/// `read_dir_async` 打开操作稳定标识。
const OP_READ_DIR_ASYNC: &str = "read_dir_async";
/// `AsyncReadDir::next_entry` 批读操作稳定标识。
const OP_READ_DIR_NEXT: &str = "read_dir_next";

/// 确认当前处于活跃的 Tokio 运行时上下文并返回其句柄，否则返回 [`FsError::RuntimeRequired`]。
pub(crate) fn current_runtime() -> Result<Handle, FsError> {
    Handle::try_current().map_err(|_| FsError::RuntimeRequired)
}

/// 在调用方 Tokio 运行时中通过单次 `spawn_blocking` 执行复合同步闭包并统一映射 join 错误。
pub(crate) async fn run_blocking<T, F>(operation: &'static str, work: F) -> Result<T, FsError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, FsError> + Send + 'static,
{
    let handle = current_runtime()?;
    handle
        .spawn_blocking(work)
        .await
        .map_err(|_| FsError::TaskJoin { operation })?
}

/// 异步跟随符号链接查询路径是否存在；仅 `NotFound` 映射为 `Ok(false)`。
pub fn try_exists_async<P: AsRef<Path>>(
    path: P,
) -> impl Future<Output = Result<bool, FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move { run_blocking(OP_TRY_EXISTS, move || sync_ops::try_exists(path)).await }
}

/// 异步跟随符号链接查询路径是否为普通文件。
pub fn is_file_async<P: AsRef<Path>>(
    path: P,
) -> impl Future<Output = Result<bool, FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move { run_blocking(OP_IS_FILE, move || sync_ops::is_file(path)).await }
}

/// 异步跟随符号链接查询路径是否为目录。
pub fn is_dir_async<P: AsRef<Path>>(
    path: P,
) -> impl Future<Output = Result<bool, FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move { run_blocking(OP_IS_DIR, move || sync_ops::is_dir(path)).await }
}

/// 异步获取跟随符号链接的文件系统元数据。
pub fn metadata_async<P: AsRef<Path>>(
    path: P,
) -> impl Future<Output = Result<fs::Metadata, FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move { run_blocking(OP_METADATA, move || sync_ops::metadata(path)).await }
}

/// 异步获取最终路径项自身的元数据，不跟随该符号链接。
pub fn symlink_metadata_async<P: AsRef<Path>>(
    path: P,
) -> impl Future<Output = Result<fs::Metadata, FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move {
        run_blocking(OP_SYMLINK_METADATA, move || {
            sync_ops::symlink_metadata(path)
        })
        .await
    }
}

/// 异步以 `create_new` 语义创建空文件，不覆盖已有目标。
pub fn create_file_async<P: AsRef<Path>>(
    path: P,
) -> impl Future<Output = Result<(), FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move { run_blocking(OP_CREATE_FILE, move || sync_ops::create_file(path)).await }
}

/// 异步创建最后一级目录，不自动创建缺失父目录。
pub fn create_dir_async<P: AsRef<Path>>(
    path: P,
) -> impl Future<Output = Result<(), FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move { run_blocking(OP_CREATE_DIR, move || sync_ops::create_dir(path)).await }
}

/// 异步递归创建缺失目录；目录已存在时幂等成功。
pub fn create_dir_all_async<P: AsRef<Path>>(
    path: P,
) -> impl Future<Output = Result<(), FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move { run_blocking(OP_CREATE_DIR_ALL, move || sync_ops::create_dir_all(path)).await }
}

/// 异步浅层列举目录直接子项；无副作用上限校验先于运行时检查执行。
pub fn list_dir_async<P: AsRef<Path>>(
    path: P,
    max_entries: usize,
) -> impl Future<Output = Result<Vec<PathBuf>, FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move {
        validate_max_entries(max_entries)?;
        run_blocking(OP_LIST_DIR, move || sync_ops::list_dir(path, max_entries)).await
    }
}

/// 异步删除单个文件或文件类符号链接。
pub fn remove_file_async<P: AsRef<Path>>(
    path: P,
) -> impl Future<Output = Result<(), FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move { run_blocking(OP_REMOVE_FILE, move || sync_ops::remove_file(path)).await }
}

/// 异步删除空目录。
pub fn remove_dir_async<P: AsRef<Path>>(
    path: P,
) -> impl Future<Output = Result<(), FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move { run_blocking(OP_REMOVE_DIR, move || sync_ops::remove_dir(path)).await }
}

/// 异步递归删除目录树及目录自身。
pub fn remove_dir_all_async<P: AsRef<Path>>(
    path: P,
) -> impl Future<Output = Result<(), FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move { run_blocking(OP_REMOVE_DIR_ALL, move || sync_ops::remove_dir_all(path)).await }
}

/// 异步直接执行 `rename` 移动文件或目录。
pub fn move_path_async<P: AsRef<Path>, Q: AsRef<Path>>(
    source: P,
    destination: Q,
) -> impl Future<Output = Result<(), FsError>> + Send + 'static {
    let source = source.as_ref().to_path_buf();
    let destination = destination.as_ref().to_path_buf();
    async move {
        run_blocking(OP_MOVE_PATH, move || {
            sync_ops::move_path(source, destination)
        })
        .await
    }
}

/// 异步复制普通文件并返回复制字节数；词法同路径检查先于运行时检查执行。
pub fn copy_file_async<P: AsRef<Path>, Q: AsRef<Path>>(
    source: P,
    destination: Q,
) -> impl Future<Output = Result<u64, FsError>> + Send + 'static {
    let source = source.as_ref().to_path_buf();
    let destination = destination.as_ref().to_path_buf();
    async move {
        validate_copy_paths(OP_COPY_FILE, &source, &destination)?;
        run_blocking(OP_COPY_FILE, move || {
            sync_ops::copy_file(source, destination)
        })
        .await
    }
}

/// 异步在 `max_bytes` 上限内读取原始字节；单次 `spawn_blocking` 完成 `open + take + read_to_end`。
pub fn read_bytes_async<P: AsRef<Path>>(
    path: P,
    max_bytes: usize,
) -> impl Future<Output = Result<Vec<u8>, FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move {
        let _ = read_budget(max_bytes)?;
        run_blocking(OP_READ_BYTES, move || sync_ops::read_bytes(path, max_bytes)).await
    }
}

/// 异步在 `max_bytes` 上限内读取并严格解码 UTF-8；单次 `spawn_blocking` 完成 `open + take + utf8`。
pub fn read_to_string_async<P: AsRef<Path>>(
    path: P,
    max_bytes: usize,
) -> impl Future<Output = Result<String, FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move {
        let _ = read_budget(max_bytes)?;
        run_blocking(OP_READ_TO_STRING, move || {
            sync_ops::read_to_string(path, max_bytes)
        })
        .await
    }
}

/// 异步创建或截断文件并写入内容；接收 `impl Into<Vec<u8>>` 避免拥有型缓冲额外深拷贝。
pub fn write_async<P: AsRef<Path>, C: Into<Vec<u8>>>(
    path: P,
    contents: C,
) -> impl Future<Output = Result<(), FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    let contents = contents.into();
    async move { run_blocking(OP_WRITE, move || sync_ops::write(path, contents)).await }
}

/// 异步执行原子写（单次 `spawn_blocking` 完成 `write_temp + sync_all + rename`）。
///
/// 接收 `impl Into<Vec<u8>>`，调用方传入 `Vec<u8>` 或 `String` 时零深拷贝。
pub fn write_atomic_async<P: AsRef<Path>, C: Into<Vec<u8>>>(
    path: P,
    contents: C,
) -> impl Future<Output = Result<(), FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    let contents = contents.into();
    async move {
        run_blocking(OP_WRITE_ATOMIC, move || {
            sync_ops::write_atomic(path, contents)
        })
        .await
    }
}

/// 异步以追加模式写入内容；接收 `impl Into<Vec<u8>>` 避免拥有型缓冲额外深拷贝。
pub fn append_async<P: AsRef<Path>, C: Into<Vec<u8>>>(
    path: P,
    contents: C,
) -> impl Future<Output = Result<(), FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    let contents = contents.into();
    async move { run_blocking(OP_APPEND, move || sync_ops::append(path, contents)).await }
}

/// 异步从指定字节偏移 `offset` 起最多读取 `max_bytes` 字节。
pub fn read_bytes_range_async<P: AsRef<Path>>(
    path: P,
    offset: u64,
    max_bytes: usize,
) -> impl Future<Output = Result<Vec<u8>, FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move {
        let _ =
            u64::try_from(max_bytes).map_err(|_| FsError::InvalidLimit { field: "max_bytes" })?;
        run_blocking(OP_READ_BYTES_RANGE, move || {
            walk::read_bytes_range(path, offset, max_bytes)
        })
        .await
    }
}

/// 异步执行流式原子文件复制（单次 `spawn_blocking` 完成 `copy_temp + sync_all + rename`）。
pub fn copy_file_atomic_async<P: AsRef<Path>, Q: AsRef<Path>>(
    source: P,
    destination: Q,
) -> impl Future<Output = Result<u64, FsError>> + Send + 'static {
    let source = source.as_ref().to_path_buf();
    let destination = destination.as_ref().to_path_buf();
    async move {
        validate_copy_paths(OP_COPY_FILE_ATOMIC, &source, &destination)?;
        run_blocking(OP_COPY_FILE_ATOMIC, move || {
            walk::copy_file_atomic(source, destination)
        })
        .await
    }
}

/// 异步有界遍历目录树（不跟随符号链接目录）；参数校验先于运行时检查执行。
pub fn walk_dir_async<P: AsRef<Path>>(
    root: P,
    options: FsWalkOptions,
) -> impl Future<Output = Result<Vec<PathBuf>, FsError>> + Send + 'static {
    let root = root.as_ref().to_path_buf();
    async move {
        options.validate()?;
        run_blocking(OP_WALK_DIR, move || walk::walk_dir(root, options)).await
    }
}

/// 基于 `std::fs::ReadDir` 与 `tokio::task::spawn_blocking` 的有界分批流式异步目录读取器。
///
/// 每次阻塞线程池切换最多拉取 `batch_size` 条目录项到内部缓冲队列中，避免将百万级目录一次性
/// 读入 `Vec<PathBuf>`，且完全不依赖 `tokio/fs`。调试输出对路径字段自动脱敏。
pub struct AsyncReadDir {
    /// 底层同步目录迭代器；耗尽、出错或取消丢弃后为 `None`。
    reader: Option<fs::ReadDir>,
    /// 用于脱敏错误报告的原始目录路径。
    path: PathBuf,
    /// 单次阻塞批读的最大条目数。
    batch_size: usize,
    /// 当前批次已读出、尚未被调用方取走的条目队列。
    buffer: VecDeque<PathBuf>,
    /// 批次读取途中遇到的错误；待前序已成功条目全部返回后再抛出。
    pending_error: Option<FsError>,
}

impl fmt::Debug for AsyncReadDir {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AsyncReadDir")
            .field("path", &REDACTED_PLACEHOLDER)
            .field("batch_size", &self.batch_size)
            .field("buffered", &self.buffer.len())
            .field("exhausted", &self.reader.is_none())
            .finish()
    }
}

/// 使用默认批次大小（64）异步打开有界分批流式目录读取器。
///
/// 不依赖 `tokio/fs`；无活跃 Tokio 运行时时返回 [`FsError::RuntimeRequired`]。
pub fn read_dir_async<P: AsRef<Path>>(
    path: P,
) -> impl Future<Output = Result<AsyncReadDir, FsError>> + Send + 'static {
    read_dir_async_with_batch(path, DEFAULT_READ_DIR_BATCH_SIZE)
}

/// 使用指定批次大小异步打开有界分批流式目录读取器。
///
/// `batch_size` 必须位于 `1..=65536` 范围内，否则在检查运行时之前返回
/// [`FsError::InvalidLimit`]。
pub fn read_dir_async_with_batch<P: AsRef<Path>>(
    path: P,
    batch_size: usize,
) -> impl Future<Output = Result<AsyncReadDir, FsError>> + Send + 'static {
    let path = path.as_ref().to_path_buf();
    async move {
        if batch_size == 0 || batch_size > MAX_READ_DIR_BATCH_SIZE {
            return Err(FsError::InvalidLimit {
                field: "batch_size",
            });
        }
        let open_path = path.clone();
        let reader = run_blocking(OP_READ_DIR_ASYNC, move || {
            fs::read_dir(&open_path)
                .map_err(|error| io_error(OP_READ_DIR_ASYNC, &open_path, &error))
        })
        .await?;
        Ok(AsyncReadDir {
            reader: Some(reader),
            path,
            batch_size,
            buffer: VecDeque::new(),
            pending_error: None,
        })
    }
}

impl AsyncReadDir {
    /// 读取下一条目录项路径；遍历结束返回 `Ok(None)`。
    ///
    /// 内部缓冲队列非空时直接弹出而不切换阻塞线程；队列为空时通过单次
    /// `spawn_blocking` 最多补拉 `batch_size` 条目录项。若该 future 在阻塞批读完成前被
    /// 丢弃取消，底层 `ReadDir` 随阻塞任务结束安全释放，后续调用直接返回 `Ok(None)`。
    pub async fn next_entry(&mut self) -> Result<Option<PathBuf>, FsError> {
        loop {
            if let Some(entry) = self.buffer.pop_front() {
                return Ok(Some(entry));
            }
            if let Some(error) = self.pending_error.take() {
                return Err(error);
            }
            let Some(mut reader) = self.reader.take() else {
                return Ok(None);
            };
            let path = self.path.clone();
            let batch_size = self.batch_size;
            let (next_reader, batch, error) = run_blocking(OP_READ_DIR_NEXT, move || {
                let mut batch =
                    VecDeque::with_capacity(batch_size.min(DEFAULT_READ_DIR_BATCH_SIZE));
                for _ in 0..batch_size {
                    match reader.next() {
                        Some(Ok(entry)) => batch.push_back(entry.path()),
                        Some(Err(err)) => {
                            let fs_err = io_error(OP_READ_DIR_NEXT, &path, &err);
                            return Ok((None, batch, Some(fs_err)));
                        }
                        None => return Ok((None, batch, None)),
                    }
                }
                Ok((Some(reader), batch, None))
            })
            .await?;

            self.reader = next_reader;
            self.buffer = batch;
            self.pending_error = error;
        }
    }
}
