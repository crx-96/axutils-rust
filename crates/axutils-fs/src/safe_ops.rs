//! 面向受控本地目录树的安全路径校验、空祖先裁剪与持久化同步辅助。
//!
//! # 安全边界说明
//!
//! 本模块使用用户态 `symlink_metadata` 逐段检查并拒绝符号链接与非法路径组件，
//! **不等同于**内核 `openat` + `O_NOFOLLOW` 句柄链式操作，不提供完全抗 TOCTOU 竞态的沙箱保证；
//! 调用方仍应避免将高敏感特权操作暴露给可被不可信进程并发改写的共享目录。

use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

#[cfg(not(windows))]
use std::fs::File;
#[cfg(windows)]
use std::fs::OpenOptions;

use crate::{error::FsError, sync_ops::io_error};

/// `require_regular_file_no_symlink` 操作稳定标识。
const OP_REQUIRE_REGULAR_FILE: &str = "require_regular_file_no_symlink";
/// `require_dir_no_symlink` 操作稳定标识。
const OP_REQUIRE_DIR: &str = "require_dir_no_symlink";
/// `ensure_dir_chain_no_symlink` 操作稳定标识。
const OP_ENSURE_DIR_CHAIN: &str = "ensure_dir_chain_no_symlink";
/// `prune_empty_ancestors` 操作稳定标识。
const OP_PRUNE_EMPTY_ANCESTORS: &str = "prune_empty_ancestors";
/// `sync_file_and_ancestors` 操作稳定标识。
const OP_SYNC_FILE_AND_ANCESTORS: &str = "sync_file_and_ancestors";

/// 构造 `InvalidInput` 分类的脱敏 I/O 错误。
fn invalid_input_error(operation: &'static str, path: &Path) -> FsError {
    FsError::Io {
        operation,
        path: path.to_path_buf(),
        kind: io::ErrorKind::InvalidInput,
    }
}

/// 校验最终路径项自身为真实普通文件，拒绝符号链接、目录与其他特殊文件类型。
///
/// 内部使用用户态 `symlink_metadata` 检查最终路径项（不递归核验父目录段），不等同于内核
/// `O_NOFOLLOW`，不提供完全抗 TOCTOU 保证。
pub fn require_regular_file_no_symlink<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    require_regular_file_with_op(OP_REQUIRE_REGULAR_FILE, path.as_ref())
}

/// 按指定操作标识校验最终路径项为真实普通文件。
fn require_regular_file_with_op(operation: &'static str, path: &Path) -> Result<(), FsError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| io_error(operation, path, &error))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(FsError::UnsupportedEntry {
            operation,
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

/// 校验最终路径项自身为真实目录，拒绝符号链接、普通文件与其他特殊文件类型。
///
/// 内部使用用户态 `symlink_metadata` 检查最终路径项（不递归核验父目录段），不等同于内核
/// `O_NOFOLLOW`，不提供完全抗 TOCTOU 保证。
pub fn require_dir_no_symlink<P: AsRef<Path>>(path: P) -> Result<(), FsError> {
    require_dir_with_op(OP_REQUIRE_DIR, path.as_ref())
}

/// 按指定操作标识校验最终路径项为真实目录。
fn require_dir_with_op(operation: &'static str, path: &Path) -> Result<(), FsError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| io_error(operation, path, &error))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(FsError::UnsupportedEntry {
            operation,
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

/// 校验相对路径仅包含普通路径组件（拒绝 `..`、`.`、绝对路径与 Windows 盘符/根前缀）。
fn validate_normal_relative(operation: &'static str, relative: &Path) -> Result<(), FsError> {
    // Path::components() 会折叠中间或末尾的 `.`，需同步检查原始字节段以拒绝 `a/.` 与 `a/./b`。
    let has_cur_dir_segment = relative
        .as_os_str()
        .as_encoded_bytes()
        .split(|&byte| byte == b'/' || (cfg!(windows) && byte == b'\\'))
        .any(|segment| segment == b".");
    if has_cur_dir_segment
        || relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(invalid_input_error(operation, relative));
    }
    Ok(())
}

/// 将 `path` 严格剥离为 `root` 下的普通相对路径，拒绝越界与非普通组件。
fn strip_strict_normal_relative<'a>(
    operation: &'static str,
    root: &Path,
    path: &'a Path,
) -> Result<&'a Path, FsError> {
    if root.as_os_str().is_empty() || path.as_os_str().is_empty() {
        return Err(invalid_input_error(operation, path));
    }
    let relative = path
        .strip_prefix(root)
        .map_err(|_| invalid_input_error(operation, path))?;
    validate_normal_relative(operation, relative)?;
    Ok(relative)
}

/// 在 `root` 下按逐段无符号链接约束创建 `relative` 目录链，并返回拼接后的目标路径。
///
/// 校验并拒绝：
/// - 空 `root`；
/// - `relative` 中的 `..`、`.`、绝对路径、根前缀或 Windows 盘符/UNC 前缀；
/// - `root` 本身或 `relative` 路径链上任一已存在的符号链接或非目录项。
///
/// 本函数依赖用户态 `symlink_metadata` 逐段检查，不等同内核 `O_NOFOLLOW` 完全抗 TOCTOU。
pub fn ensure_dir_chain_no_symlink<P: AsRef<Path>, Q: AsRef<Path>>(
    root: P,
    relative: Q,
) -> Result<PathBuf, FsError> {
    let root = root.as_ref();
    let relative = relative.as_ref();
    if root.as_os_str().is_empty() {
        return Err(invalid_input_error(OP_ENSURE_DIR_CHAIN, root));
    }
    validate_normal_relative(OP_ENSURE_DIR_CHAIN, relative)?;

    // 先确保根目录存在且本身不是符号链接，避免后续逐段创建落入链接目标目录。
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(root)
                .map_err(|create_err| io_error(OP_ENSURE_DIR_CHAIN, root, &create_err))?;
        }
        Err(error) => return Err(io_error(OP_ENSURE_DIR_CHAIN, root, &error)),
        Ok(_) => {}
    }
    require_dir_with_op(OP_ENSURE_DIR_CHAIN, root)?;

    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component.as_os_str());
        match fs::create_dir(&current) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io_error(OP_ENSURE_DIR_CHAIN, &current, &error)),
        }
        // AlreadyExists 可能是符号链接或普通文件，每次创建后均需复核类型。
        require_dir_with_op(OP_ENSURE_DIR_CHAIN, &current)?;
    }

    Ok(current)
}

/// 从最深层目录向 `root` 方向逐级原子删除空目录，严格保留 `root` 本身。
///
/// - 拒绝越出 `root` 或包含 `..`、`.`、绝对/盘符前缀的路径；
/// - 自顶向下核验路径链上已存在的目录均非符号链接，防止沿链接误删外部空目录；
/// - 遇到 `DirectoryNotEmpty` 立即停止（非空目录的上级必非空）；
/// - 并发删除导致的 `NotFound` 幂等忽略并继续向上尝试。
///
/// 本函数依赖用户态 `symlink_metadata` 检查，不等同内核 `O_NOFOLLOW` 完全抗 TOCTOU。
pub fn prune_empty_ancestors<P: AsRef<Path>, Q: AsRef<Path>>(
    root: P,
    deepest_dir: Q,
) -> Result<(), FsError> {
    let root = root.as_ref();
    let deepest_dir = deepest_dir.as_ref();
    let relative = strip_strict_normal_relative(OP_PRUNE_EMPTY_ANCESTORS, root, deepest_dir)?;

    match require_dir_with_op(OP_PRUNE_EMPTY_ANCESTORS, root) {
        Err(FsError::Io {
            kind: io::ErrorKind::NotFound,
            ..
        }) => return Ok(()),
        result => result?,
    }

    // 自顶向下收集真实存在的非符号链接子目录，严格不包含 root。
    let mut current = root.to_path_buf();
    let mut existing_children = Vec::new();
    for component in relative.components() {
        current.push(component.as_os_str());
        match require_dir_with_op(OP_PRUNE_EMPTY_ANCESTORS, &current) {
            Ok(()) => existing_children.push(current.clone()),
            Err(FsError::Io {
                kind: io::ErrorKind::NotFound,
                ..
            }) => break,
            Err(error) => return Err(error),
        }
    }

    for directory in existing_children.iter().rev() {
        match fs::remove_dir(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error(OP_PRUNE_EMPTY_ANCESTORS, directory, &error)),
        }
    }

    Ok(())
}

/// 持久化同步目标文件及其位于 `root` 内的全部父目录链（至 `root` 自身）。
///
/// - 跨平台对 `file_path` 执行 `sync_all`（Windows 平台使用读写句柄以满足 `FlushFileBuffers`
///   要求，其余平台以只读句柄打开）；
/// - Unix 平台额外从文件父目录逐级向 `root` 执行目录 `sync_all`，非 Unix 平台忽略目录刷盘；
/// - 拒绝越出 `root`、等同于 `root` 或路径链上包含符号链接的输入。
///
/// 本函数依赖用户态 `symlink_metadata` 检查，不等同内核 `O_NOFOLLOW` 完全抗 TOCTOU。
pub fn sync_file_and_ancestors<P: AsRef<Path>, Q: AsRef<Path>>(
    root: P,
    file_path: Q,
) -> Result<(), FsError> {
    let root = root.as_ref();
    let file_path = file_path.as_ref();
    let relative = strip_strict_normal_relative(OP_SYNC_FILE_AND_ANCESTORS, root, file_path)?;
    if relative.as_os_str().is_empty() {
        return Err(invalid_input_error(OP_SYNC_FILE_AND_ANCESTORS, file_path));
    }
    let parent_relative = relative
        .parent()
        .ok_or_else(|| invalid_input_error(OP_SYNC_FILE_AND_ANCESTORS, file_path))?;

    // 逐级核验从 root 到文件父目录均非符号链接，再核验目标本身为普通文件。
    require_dir_with_op(OP_SYNC_FILE_AND_ANCESTORS, root)?;
    let mut current = root.to_path_buf();
    let mut directories = vec![current.clone()];
    for component in parent_relative.components() {
        current.push(component.as_os_str());
        require_dir_with_op(OP_SYNC_FILE_AND_ANCESTORS, &current)?;
        directories.push(current.clone());
    }
    require_regular_file_with_op(OP_SYNC_FILE_AND_ANCESTORS, file_path)?;

    // Windows 的 FlushFileBuffers 要求可写句柄；Unix 只读句柄即可 fsync，兼容只读文件。
    #[cfg(windows)]
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(file_path)
        .map_err(|error| io_error(OP_SYNC_FILE_AND_ANCESTORS, file_path, &error))?;
    #[cfg(not(windows))]
    let file = File::open(file_path)
        .map_err(|error| io_error(OP_SYNC_FILE_AND_ANCESTORS, file_path, &error))?;
    file.sync_all()
        .map_err(|error| io_error(OP_SYNC_FILE_AND_ANCESTORS, file_path, &error))?;

    #[cfg(unix)]
    for directory in directories.iter().rev() {
        File::open(directory)
            .and_then(|dir| dir.sync_all())
            .map_err(|error| io_error(OP_SYNC_FILE_AND_ANCESTORS, directory, &error))?;
    }
    #[cfg(not(unix))]
    let _ = directories;

    Ok(())
}
