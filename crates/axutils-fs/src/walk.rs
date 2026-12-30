//! 扩展同步文件操作：有界偏移区间读取、流式原子复制与显式栈有界目录树遍历。

use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use crate::{
    error::FsError,
    sync_ops::{
        create_atomic_temp_file, ensure_regular_file, io_error, pair_io_error, validate_copy_paths,
        validate_max_entries,
    },
};

/// `read_bytes_range` 操作稳定标识。
pub(crate) const OP_READ_BYTES_RANGE: &str = "read_bytes_range";
/// `copy_file_atomic` 操作稳定标识。
pub(crate) const OP_COPY_FILE_ATOMIC: &str = "copy_file_atomic";
/// `walk_dir` 操作稳定标识。
pub(crate) const OP_WALK_DIR: &str = "walk_dir";

/// 单次区间读取初始预分配上限（1 MiB）。
const MAX_INITIAL_RANGE_CAPACITY: usize = 1024 * 1024;

/// 从文件指定字节偏移 `offset` 起最多读取 `max_bytes` 字节，不超出上限也不因文件更长而报错。
///
/// 适用于大文件魔数嗅探、分段校验或尾部切片读取：
/// - 若 `offset` 大于等于文件实际长度，返回空 `Vec`；
/// - `max_bytes == 0` 仍校验文件可打开，随后返回空 `Vec`；
/// - 若 `max_bytes` 无法转换为 `u64` 则返回 [`FsError::InvalidLimit`]。
pub fn read_bytes_range<P: AsRef<Path>>(
    path: P,
    offset: u64,
    max_bytes: usize,
) -> Result<Vec<u8>, FsError> {
    let path = path.as_ref();
    let limit_u64 =
        u64::try_from(max_bytes).map_err(|_| FsError::InvalidLimit { field: "max_bytes" })?;
    let mut file = File::open(path).map_err(|error| io_error(OP_READ_BYTES_RANGE, path, &error))?;
    if max_bytes == 0 {
        if file.metadata().is_ok_and(|meta| meta.is_dir()) {
            return Err(io_error(
                OP_READ_BYTES_RANGE,
                path,
                &io::Error::from(io::ErrorKind::IsADirectory),
            ));
        }
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| io_error(OP_READ_BYTES_RANGE, path, &error))?;

    let initial_capacity = file
        .metadata()
        .ok()
        .map(|meta| meta.len().saturating_sub(offset))
        .and_then(|remaining| usize::try_from(remaining).ok())
        .map_or(0, |len| len.min(max_bytes).min(MAX_INITIAL_RANGE_CAPACITY));
    let mut buffer = Vec::with_capacity(initial_capacity);
    Read::by_ref(&mut file)
        .take(limit_u64)
        .read_to_end(&mut buffer)
        .map_err(|error| io_error(OP_READ_BYTES_RANGE, path, &error))?;
    Ok(buffer)
}

/// 在目标同目录创建独占临时文件、流式复制源文件并 `sync_all` 后原子替换目标文件。
///
/// 与 [`crate::copy_file`] 不同，本函数在复制或刷盘失败时不会留下半写脏目标文件，且无需将
/// 大文件整份读入内存；源与目标路径必须词法不同且均为普通文件（目标允许不存在），目标父目录
/// 必须已存在。
pub fn copy_file_atomic<P: AsRef<Path>, Q: AsRef<Path>>(
    source: P,
    destination: Q,
) -> Result<u64, FsError> {
    let source = source.as_ref();
    let destination = destination.as_ref();
    validate_copy_paths(OP_COPY_FILE_ATOMIC, source, destination)?;

    ensure_regular_file(
        OP_COPY_FILE_ATOMIC,
        source,
        fs::symlink_metadata(source),
        source,
        destination,
        false,
    )?;
    ensure_regular_file(
        OP_COPY_FILE_ATOMIC,
        destination,
        fs::symlink_metadata(destination),
        source,
        destination,
        true,
    )?;

    let mut src_file = File::open(source)
        .map_err(|error| pair_io_error(OP_COPY_FILE_ATOMIC, source, destination, &error))?;
    let parent = match destination.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("target");

    let (tmp_path, mut tmp_file) = create_atomic_temp_file(parent, file_name)
        .map_err(|error| pair_io_error(OP_COPY_FILE_ATOMIC, source, destination, &error))?;
    let copy_result = io::copy(&mut src_file, &mut tmp_file).and_then(|copied| {
        tmp_file.sync_all()?;
        Ok(copied)
    });
    // Windows 在 rename 前必须先释放临时文件写入句柄。
    drop(tmp_file);
    drop(src_file);

    let copied = match copy_result {
        Ok(copied) => copied,
        Err(error) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(pair_io_error(
                OP_COPY_FILE_ATOMIC,
                source,
                destination,
                &error,
            ));
        }
    };

    if let Err(error) = fs::rename(&tmp_path, destination) {
        let _ = fs::remove_file(&tmp_path);
        return Err(pair_io_error(
            OP_COPY_FILE_ATOMIC,
            source,
            destination,
            &error,
        ));
    }

    Ok(copied)
}

/// [`walk_dir`] 有界目录树遍历选项。
///
/// 默认最大深度 32 层、最多返回 10_000 条记录、仅包含非目录文件且绝不跟随符号链接目录，
/// 防止软链接成环或超大目录树耗尽内存与栈空间。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FsWalkOptions {
    /// 允许向下展开的最大目录层级（`1` 表示仅扫描根目录的直接子项）。
    max_depth: usize,
    /// 累计允许扫描的目录项硬上限（含文件与子目录，不含根目录本身）。
    max_entries: usize,
    /// 是否将遇到的子目录路径本身也纳入返回结果。
    include_dirs: bool,
}

impl Default for FsWalkOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl FsWalkOptions {
    /// 创建默认遍历选项（`max_depth = 32`、`max_entries = 10_000`、`include_dirs = false`）。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_depth: 32,
            max_entries: 10_000,
            include_dirs: false,
        }
    }

    /// 设置最大遍历深度（必须 `>= 1`；`1` 仅包含根目录直接子项）。
    #[must_use]
    pub const fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// 设置最大扫描条目预算（包含所有遍历到的文件与子目录；即使 `include_dirs = false`，
    /// 扫描总条目超过上限也会立即返回 [`FsError::DirectoryEntriesTooMany`]，防止海量空目录树耗尽内存）。
    #[must_use]
    pub const fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries;
        self
    }

    /// 控制是否将子目录路径本身也包含在返回结果中。
    #[must_use]
    pub const fn with_include_dirs(mut self, include_dirs: bool) -> Self {
        self.include_dirs = include_dirs;
        self
    }

    /// 返回当前最大遍历深度配置。
    #[must_use]
    pub const fn max_depth(&self) -> usize {
        self.max_depth
    }

    /// 返回当前最大条目上限配置。
    #[must_use]
    pub const fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// 返回是否包含子目录路径。
    #[must_use]
    pub const fn include_dirs(&self) -> bool {
        self.include_dirs
    }

    /// 校验遍历参数合法性（`max_depth >= 1` 且 `max_entries < usize::MAX`）。
    pub(crate) fn validate(&self) -> Result<(), FsError> {
        if self.max_depth == 0 {
            return Err(FsError::InvalidLimit { field: "max_depth" });
        }
        validate_max_entries(self.max_entries)
    }
}

/// 使用显式栈迭代有界遍历目录树，不跟随符号链接目录，防止软链成环与递归爆栈。
///
/// - 根目录本身必须为真实目录（非符号链接），否则按目录检查失败返回对应 [`FsError`]；
/// - 遇到符号链接子项时仅将其视为非目录叶项（不递归展开）；
/// - 累计扫描到的总目录项数（含文件与子目录，即使 `include_dirs = false`）超过
///   `options.max_entries()` 时立即中止并返回 [`FsError::DirectoryEntriesTooMany`]，
///   避免海量空子目录树耗尽内存或阻塞工作线程。
pub fn walk_dir<P: AsRef<Path>>(root: P, options: FsWalkOptions) -> Result<Vec<PathBuf>, FsError> {
    options.validate()?;
    let root = root.as_ref();
    let root_meta =
        fs::symlink_metadata(root).map_err(|error| io_error(OP_WALK_DIR, root, &error))?;
    if !root_meta.file_type().is_dir() {
        return Err(FsError::UnsupportedEntry {
            operation: OP_WALK_DIR,
            path: root.to_path_buf(),
        });
    }

    let mut results = Vec::new();
    let mut visited_entries = 0usize;
    let mut stack = vec![(root.to_path_buf(), 1usize)];

    while let Some((dir, depth)) = stack.pop() {
        let entries = fs::read_dir(&dir).map_err(|error| io_error(OP_WALK_DIR, &dir, &error))?;
        let mut subdirs = Vec::new();

        for entry_result in entries {
            let entry = entry_result.map_err(|error| io_error(OP_WALK_DIR, &dir, &error))?;
            // 对所有扫描到的条目（含不输出的空子目录）统一施加预算上限，防止空目录炸弹 OOM。
            if visited_entries >= options.max_entries {
                return Err(FsError::DirectoryEntriesTooMany {
                    path: root.to_path_buf(),
                    limit: options.max_entries,
                });
            }
            visited_entries += 1;

            let path = entry.path();
            // 使用 entry.file_type()（不跟随符号链接）防止软链目录成环。
            let file_type = entry
                .file_type()
                .map_err(|error| io_error(OP_WALK_DIR, &path, &error))?;

            if file_type.is_dir() {
                if options.include_dirs {
                    results.push(path.clone());
                }
                if depth < options.max_depth {
                    subdirs.push((path, depth + 1));
                }
            } else {
                results.push(path);
            }
        }

        // 逆序压栈以保持各层近似自然遍历顺序。
        stack.extend(subdirs.into_iter().rev());
    }

    Ok(results)
}
