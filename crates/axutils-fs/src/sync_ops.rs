//! 同步文件系统执行核心及前后端共用的纯校验、错误映射函数。

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::error::FsError;

/// `try_exists` 操作稳定标识。
pub(crate) const OP_TRY_EXISTS: &str = "try_exists";
/// `is_file` 操作稳定标识。
pub(crate) const OP_IS_FILE: &str = "is_file";
/// `is_dir` 操作稳定标识。
pub(crate) const OP_IS_DIR: &str = "is_dir";
/// `metadata` 操作稳定标识。
pub(crate) const OP_METADATA: &str = "metadata";
/// `symlink_metadata` 操作稳定标识。
pub(crate) const OP_SYMLINK_METADATA: &str = "symlink_metadata";
/// `create_file` 操作稳定标识。
pub(crate) const OP_CREATE_FILE: &str = "create_file";
/// `create_dir` 操作稳定标识。
pub(crate) const OP_CREATE_DIR: &str = "create_dir";
/// `create_dir_all` 操作稳定标识。
pub(crate) const OP_CREATE_DIR_ALL: &str = "create_dir_all";
/// `list_dir` 操作稳定标识。
pub(crate) const OP_LIST_DIR: &str = "list_dir";
/// `remove_file` 操作稳定标识。
pub(crate) const OP_REMOVE_FILE: &str = "remove_file";
/// `remove_dir` 操作稳定标识。
pub(crate) const OP_REMOVE_DIR: &str = "remove_dir";
/// `remove_dir_all` 操作稳定标识。
pub(crate) const OP_REMOVE_DIR_ALL: &str = "remove_dir_all";
/// `move_path` 操作稳定标识。
pub(crate) const OP_MOVE_PATH: &str = "move_path";
/// `copy_file` 操作稳定标识。
pub(crate) const OP_COPY_FILE: &str = "copy_file";
/// `read_bytes` 操作稳定标识。
pub(crate) const OP_READ_BYTES: &str = "read_bytes";
/// `read_to_string` 操作稳定标识。
pub(crate) const OP_READ_TO_STRING: &str = "read_to_string";
/// `write` 操作稳定标识。
pub(crate) const OP_WRITE: &str = "write";
/// `write_atomic` 操作稳定标识。
pub(crate) const OP_WRITE_ATOMIC: &str = "write_atomic";
/// `append` 操作稳定标识。
pub(crate) const OP_APPEND: &str = "append";

/// 单次文件读取初始预分配上限（1 MiB），防止恶意或虚拟文件超大元数据触发过度预分配。
const MAX_INITIAL_READ_CAPACITY: usize = 1024 * 1024;

/// 原子写同目录临时文件名生成的进程内单调计数器。
static ATOMIC_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 原子写临时文件命名冲突最大重试次数。
const ATOMIC_TMP_MAX_ATTEMPTS: usize = 64;

/// 将单路径 I/O 失败压缩为稳定操作、调用方路径与错误分类，不保存后端原始文本。
pub(crate) fn io_error(operation: &'static str, path: &Path, error: &io::Error) -> FsError {
    FsError::Io {
        operation,
        path: path.to_path_buf(),
        kind: error.kind(),
    }
}

/// 将双路径 I/O 失败压缩为稳定操作、源/目标路径与错误分类。
pub(crate) fn pair_io_error(
    operation: &'static str,
    source: &Path,
    destination: &Path,
    error: &io::Error,
) -> FsError {
    FsError::PairIo {
        operation,
        source: source.to_path_buf(),
        destination: destination.to_path_buf(),
        kind: error.kind(),
    }
}

/// 校验目录条目上限不溢出（`0` 为合法空目录上限，`usize::MAX` 被拒绝）。
pub(crate) fn validate_max_entries(max_entries: usize) -> Result<(), FsError> {
    if max_entries == usize::MAX {
        Err(FsError::InvalidLimit {
            field: "max_entries",
        })
    } else {
        Ok(())
    }
}

/// 为有界读取计算 `max_bytes + 1` 的探测预算，并校验平台 `usize`/`u64` 范围不溢出。
pub(crate) fn read_budget(max_bytes: usize) -> Result<u64, FsError> {
    max_bytes
        .checked_add(1)
        .and_then(|value| u64::try_from(value).ok())
        .ok_or(FsError::InvalidLimit { field: "max_bytes" })
}

/// 校验最终路径项为普通文件，按调用方策略允许目标缺失；不提供抗 TOCTOU 保证。
pub(crate) fn ensure_regular_file(
    operation: &'static str,
    path: &Path,
    metadata: Result<fs::Metadata, io::Error>,
    source: &Path,
    destination: &Path,
    allow_missing: bool,
) -> Result<(), FsError> {
    match metadata {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(FsError::UnsupportedEntry {
            operation,
            path: path.to_path_buf(),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound && allow_missing => Ok(()),
        Err(error) => Err(pair_io_error(operation, source, destination, &error)),
    }
}

/// 在任何复制副作用前拒绝词法相同的源与目标路径；不检测硬链接或规范化别名。
pub(crate) fn validate_copy_paths(source: &Path, destination: &Path) -> Result<(), FsError> {
    if source == destination {
        return Err(FsError::PairIo {
            operation: OP_COPY_FILE,
            source: source.to_path_buf(),
            destination: destination.to_path_buf(),
            kind: io::ErrorKind::InvalidInput,
        });
    }
    Ok(())
}

/// 跟随符号链接查询路径是否存在；仅将 `NotFound` 映射为 `Ok(false)`，其他错误透传。
pub fn try_exists<P: AsRef<Path>>(path: P) -> Result<bool, FsError> {
    let path = path.as_ref();
    match fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_error(OP_TRY_EXISTS, path, &error)),
    }
}

/// 跟随符号链接查询路径是否为普通文件；不存在返回 `Ok(false)`。
pub fn is_file<P: AsRef<Path>>(path: P) -> Result<bool, FsError> {
    let path = path.as_ref();
    match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_error(OP_IS_FILE, path, &error)),
    }
}

/// 跟随符号链接查询路径是否为目录；不存在返回 `Ok(false)`。
pub fn is_dir<P: AsRef<Path>>(path: P) -> Result<bool, FsError> {
    let path = path.as_ref();
    match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_error(OP_IS_DIR, path, &error)),
    }
}

/// 获取跟随符号链接的文件系统元数据。
pub fn metadata<P: AsRef<Path>>(path: P) -> Result<fs::Metadata, FsError> {
    let path = path.as_ref();
    fs::metadata(path).map_err(|error| io_error(OP_METADATA, path, &error))
}

/// 获取最终路径项自身的元数据，不跟随该符号链接。
pub fn symlink_metadata<P: AsRef<Path>>(path: P) -> Result<fs::Metadata, FsError> {
    let path = path.as_ref();
    fs::symlink_metadata(path).map_err(|error| io_error(OP_SYMLINK_METADATA, path, &error))
}

/// 以 `create_new` 独占语义创建空文件，不覆盖已有文件、目录或符号链接。
pub fn create_file<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    let path = path.as_ref();
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map(|_| ())
        .map_err(|error| io_error(OP_CREATE_FILE, path, &error))
}

/// 仅创建最后一级目录，不隐式创建缺失的父目录。
pub fn create_dir<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    let path = path.as_ref();
    fs::create_dir(path).map_err(|error| io_error(OP_CREATE_DIR, path, &error))
}

/// 递归创建缺失的目录；目标目录已存在时幂等成功。
pub fn create_dir_all<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    let path = path.as_ref();
    fs::create_dir_all(path).map_err(|error| io_error(OP_CREATE_DIR_ALL, path, &error))
}

/// 浅层列出目录直接子项，超过 `max_entries` 时立即中止并返回 [`FsError::DirectoryEntriesTooMany`]。
///
/// `max_entries == 0` 仅接受空目录；`max_entries == usize::MAX` 在任何 I/O 前返回
/// [`FsError::InvalidLimit`]。返回列表不保证顺序。
pub fn list_dir<P: AsRef<Path>>(path: P, max_entries: usize) -> Result<Vec<PathBuf>, FsError> {
    let path = path.as_ref();
    validate_max_entries(max_entries)?;

    let entries = fs::read_dir(path).map_err(|error| io_error(OP_LIST_DIR, path, &error))?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| io_error(OP_LIST_DIR, path, &error))?;
        if paths.len() == max_entries {
            return Err(FsError::DirectoryEntriesTooMany {
                path: path.to_path_buf(),
                limit: max_entries,
            });
        }
        paths.push(entry.path());
    }
    Ok(paths)
}

/// 删除单个文件或文件类符号链接；目标缺失时返回错误而非静默成功。
pub fn remove_file<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    let path = path.as_ref();
    fs::remove_file(path).map_err(|error| io_error(OP_REMOVE_FILE, path, &error))
}

/// 删除空目录，不递归删除其内容。
pub fn remove_dir<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    let path = path.as_ref();
    fs::remove_dir(path).map_err(|error| io_error(OP_REMOVE_DIR, path, &error))
}

/// 递归删除目录树及目录自身；不可回滚，仅应对受信路径使用。
pub fn remove_dir_all<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    let path = path.as_ref();
    fs::remove_dir_all(path).map_err(|error| io_error(OP_REMOVE_DIR_ALL, path, &error))
}

/// 直接调用底层 `rename` 移动文件或目录，不执行跨设备复制回退。
pub fn move_path<P: AsRef<Path>, Q: AsRef<Path>>(source: P, destination: Q) -> Result<(), FsError> {
    let source = source.as_ref();
    let destination = destination.as_ref();
    fs::rename(source, destination)
        .map_err(|error| pair_io_error(OP_MOVE_PATH, source, destination, &error))
}

/// 预检源/目标路径词法不同且均为普通文件（目标允许不存在）后复制并返回复制字节数。
pub fn copy_file<P: AsRef<Path>, Q: AsRef<Path>>(
    source: P,
    destination: Q,
) -> Result<u64, FsError> {
    let source = source.as_ref();
    let destination = destination.as_ref();
    validate_copy_paths(source, destination)?;

    ensure_regular_file(
        OP_COPY_FILE,
        source,
        fs::symlink_metadata(source),
        source,
        destination,
        false,
    )?;
    ensure_regular_file(
        OP_COPY_FILE,
        destination,
        fs::symlink_metadata(destination),
        source,
        destination,
        true,
    )?;

    fs::copy(source, destination)
        .map_err(|error| pair_io_error(OP_COPY_FILE, source, destination, &error))
}

/// 按上限加一字节流式读取原始字节，超过上限时拒绝并保留操作名。
fn read_bytes_with_operation(
    path: &Path,
    max_bytes: usize,
    operation: &'static str,
) -> Result<Vec<u8>, FsError> {
    let budget = read_budget(max_bytes)?;
    let mut file = File::open(path).map_err(|error| io_error(operation, path, &error))?;
    // 结合文件元数据做有界预分配，兼顾性能与防恶意超大元数据 OOM。
    let initial_capacity = file
        .metadata()
        .ok()
        .and_then(|meta| usize::try_from(meta.len()).ok())
        .map_or(0, |len| len.min(max_bytes).min(MAX_INITIAL_READ_CAPACITY));
    let mut buffer = Vec::with_capacity(initial_capacity);
    Read::by_ref(&mut file)
        .take(budget)
        .read_to_end(&mut buffer)
        .map_err(|error| io_error(operation, path, &error))?;

    if buffer.len() > max_bytes {
        return Err(FsError::FileTooLarge {
            path: path.to_path_buf(),
            limit: max_bytes,
        });
    }
    Ok(buffer)
}

/// 在 `max_bytes` 上限内流式读取原始字节，不解释编码。
///
/// 内部以 `open + take(max_bytes + 1)` 探测超限；`0` 为合法上限，`usize::MAX` 返回
/// [`FsError::InvalidLimit`]。
pub fn read_bytes<P: AsRef<Path>>(path: P, max_bytes: usize) -> Result<Vec<u8>, FsError> {
    read_bytes_with_operation(path.as_ref(), max_bytes, OP_READ_BYTES)
}

/// 在 `max_bytes` 上限内流式读取并执行严格 UTF-8 解码，不剥离 BOM 也不做有损替换。
pub fn read_to_string<P: AsRef<Path>>(path: P, max_bytes: usize) -> Result<String, FsError> {
    let path = path.as_ref();
    let buffer = read_bytes_with_operation(path, max_bytes, OP_READ_TO_STRING)?;
    String::from_utf8(buffer).map_err(|_| FsError::NotUtf8 {
        path: path.to_path_buf(),
    })
}

/// 创建或截断目标文件并写入全部字节（非原子写入，不自动创建父目录）。
pub fn write<P: AsRef<Path>, C: AsRef<[u8]>>(path: P, contents: C) -> Result<(), FsError> {
    let path = path.as_ref();
    fs::write(path, contents.as_ref()).map_err(|error| io_error(OP_WRITE, path, &error))
}

/// 在目标同目录创建独占临时文件、写入并 `sync_all` 后原子 `rename` 替换目标文件。
///
/// 目标父目录必须已经存在；任何写入、刷盘或重命名失败都会尽力清理临时文件，不会留下
/// 半写状态的目标文件。不自动创建父目录，也不对父目录本身执行平台特定的 `fsync`。
pub fn write_atomic<P: AsRef<Path>, C: AsRef<[u8]>>(path: P, contents: C) -> Result<(), FsError> {
    let path = path.as_ref();
    let contents = contents.as_ref();
    let parent = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("target");

    // 1. 在同目录以 create_new 创建唯一临时文件，保证同文件系统原子 rename。
    let (tmp_path, mut tmp_file) = create_atomic_temp_file(parent, file_name, path)?;

    // 2. 写入全量数据并刷盘后关闭文件句柄（Windows 上 rename 前必须先关闭写入句柄）。
    let write_result = tmp_file
        .write_all(contents)
        .and_then(|()| tmp_file.sync_all());
    drop(tmp_file);

    if let Err(error) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(io_error(OP_WRITE_ATOMIC, path, &error));
    }

    // 3. 将已刷盘的临时文件原子重命名到目标路径；失败时清理临时文件。
    if let Err(error) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(io_error(OP_WRITE_ATOMIC, path, &error));
    }

    Ok(())
}

/// 在 `parent` 目录中独占创建原子写使用的临时文件，自动重试避开偶发重名。
fn create_atomic_temp_file(
    parent: &Path,
    file_name: &str,
    target_path: &Path,
) -> Result<(PathBuf, File), FsError> {
    let pid = process::id();
    for _ in 0..ATOMIC_TMP_MAX_ATTEMPTS {
        let seq = ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}.axutils-tmp-{pid}-{seq}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io_error(OP_WRITE_ATOMIC, target_path, &error)),
        }
    }
    Err(FsError::Io {
        operation: OP_WRITE_ATOMIC,
        path: target_path.to_path_buf(),
        kind: io::ErrorKind::AlreadyExists,
    })
}

/// 以内核追加模式打开（不存在则创建）并写入全部字节。
pub fn append<P: AsRef<Path>, C: AsRef<[u8]>>(path: P, contents: C) -> Result<(), FsError> {
    let path = path.as_ref();
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| io_error(OP_APPEND, path, &error))?;
    file.write_all(contents.as_ref())
        .map_err(|error| io_error(OP_APPEND, path, &error))
}

#[cfg(test)]
mod tests {
    use super::{read_budget, validate_max_entries};
    use crate::error::FsError;

    #[test]
    fn validates_limits_without_io() {
        assert_eq!(read_budget(0), Ok(1));
        assert_eq!(
            read_budget(usize::MAX),
            Err(FsError::InvalidLimit { field: "max_bytes" })
        );
        assert_eq!(
            validate_max_entries(usize::MAX),
            Err(FsError::InvalidLimit {
                field: "max_entries"
            })
        );
        assert_eq!(validate_max_entries(0), Ok(()));
    }
}
