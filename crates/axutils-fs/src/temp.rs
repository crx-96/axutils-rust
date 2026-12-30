//! 基于 `tempfile` 统一实现的同步与异步受控临时文件及目录。
//!
//! - [`FsTempConfig`] 私有化所有字段并前置校验前后缀，直接承接同步与异步临时资源工厂能力；
//! - 彻底移除 `async-tempfile`，异步包装同样基于 `tempfile` + `spawn_blocking` 实现，
//!   并提供可观察删除错误的 [`FsAsyncTempFile::close_async`] / [`FsAsyncTempDir::close_async`]；
//! - 所有包装类型的 [`fmt::Debug`] 均脱敏，不泄露系统或业务临时路径。

use std::{
    env, fmt,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use axutils_core::secret::REDACTED_PLACEHOLDER;
use tempfile::{Builder as TempBuilder, NamedTempFile, TempDir};

use crate::error::FsError;

#[cfg(feature = "async")]
mod async_temp;

#[cfg(feature = "async")]
pub use async_temp::{
    FsAsyncTempDir, FsAsyncTempFile, create_temp_dir_async, create_temp_file_async,
};

/// 创建同步临时文件操作标识。
const OP_CREATE_TEMP_FILE: &str = "create_temp_file";
/// 创建同步临时目录操作标识。
const OP_CREATE_TEMP_DIR: &str = "create_temp_dir";
/// 关闭同步临时文件操作标识。
const OP_CLOSE_TEMP_FILE: &str = "close_temp_file";
/// 关闭同步临时目录操作标识。
const OP_CLOSE_TEMP_DIR: &str = "close_temp_dir";

/// 临时文件与临时目录创建策略配置（私有字段防绕过校验）。
///
/// 配置本身仅保存拥有型参数，不在构造时访问文件系统或修改进程级临时目录。
/// `prefix` 与 `suffix` 仅接受单个文件名片段，禁止包含 `/`、`\` 或 `\0`；
/// 若指定 `directory`，创建时该目录必须已经存在，本类型不会自动创建父目录。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct FsTempConfig {
    /// 临时对象的父目录；`None` 表示使用系统默认临时目录。
    directory: Option<PathBuf>,
    /// 临时对象名称前缀。
    prefix: Option<String>,
    /// 临时对象名称后缀。
    suffix: Option<String>,
}

impl fmt::Debug for FsTempConfig {
    /// 调试输出隐藏父目录路径，仅展示是否配置了目录与前后缀状态。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FsTempConfig")
            .field(
                "directory",
                &self.directory.as_ref().map(|_| REDACTED_PLACEHOLDER),
            )
            .field("has_prefix", &self.prefix.is_some())
            .field("has_suffix", &self.suffix.is_some())
            .finish()
    }
}

impl FsTempConfig {
    /// 创建使用系统默认临时目录且无自定义前后缀的配置。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 指定已存在的临时对象父目录；此方法不访问文件系统。
    #[must_use]
    pub fn with_directory<P: Into<PathBuf>>(mut self, directory: P) -> Self {
        self.directory = Some(directory.into());
        self
    }

    /// 设置临时对象名称前缀；包含 `/`、`\` 或 NUL 时立即返回 [`FsError::InvalidConfig`]。
    pub fn with_prefix<S: Into<String>>(mut self, prefix: S) -> Result<Self, FsError> {
        let prefix = prefix.into();
        validate_affix("prefix", &prefix)?;
        self.prefix = Some(prefix);
        Ok(self)
    }

    /// 设置临时对象名称后缀；包含 `/`、`\` 或 NUL 时立即返回 [`FsError::InvalidConfig`]。
    pub fn with_suffix<S: Into<String>>(mut self, suffix: S) -> Result<Self, FsError> {
        let suffix = suffix.into();
        validate_affix("suffix", &suffix)?;
        self.suffix = Some(suffix);
        Ok(self)
    }

    /// 返回配置的父目录路径引用（若已显式指定）。
    #[must_use]
    pub fn directory(&self) -> Option<&Path> {
        self.directory.as_deref()
    }

    /// 返回配置的名称前缀（若已设置）。
    #[must_use]
    pub fn prefix(&self) -> Option<&str> {
        self.prefix.as_deref()
    }

    /// 返回配置的名称后缀（若已设置）。
    #[must_use]
    pub fn suffix(&self) -> Option<&str> {
        self.suffix.as_deref()
    }

    /// 按当前配置创建一个同步受控命名临时文件。
    pub fn create_file(&self) -> Result<FsTempFile, FsError> {
        create_named_temp_file(self, OP_CREATE_TEMP_FILE).map(|inner| FsTempFile { inner })
    }

    /// 按当前配置创建一个同步受控命名临时目录。
    pub fn create_dir(&self) -> Result<FsTempDir, FsError> {
        create_named_temp_dir(self, OP_CREATE_TEMP_DIR).map(|inner| FsTempDir { inner })
    }

    /// 解析用于错误记录的父目录路径（仅在创建失败时调用）。
    fn fallback_directory(&self) -> PathBuf {
        self.directory.clone().unwrap_or_else(env::temp_dir)
    }

    /// 校验显式配置的父目录已存在且确实为目录。
    fn validate_directory(&self, operation: &'static str) -> Result<(), FsError> {
        let Some(directory) = self.directory.as_deref() else {
            return Ok(());
        };
        match fs::metadata(directory) {
            Ok(metadata) if metadata.is_dir() => Ok(()),
            Ok(_) => Err(FsError::Io {
                operation,
                path: directory.to_path_buf(),
                kind: io::ErrorKind::NotADirectory,
            }),
            Err(error) => Err(FsError::Io {
                operation,
                path: directory.to_path_buf(),
                kind: error.kind(),
            }),
        }
    }
}

/// 同步受控命名临时文件包装；离开作用域时自动删除，需要观察删除错误时调用 [`Self::close`]。
pub struct FsTempFile {
    /// 底层 `tempfile` 句柄。
    inner: NamedTempFile,
}

impl fmt::Debug for FsTempFile {
    /// 调试输出隐藏真实临时文件路径。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FsTempFile")
            .field("path", &REDACTED_PLACEHOLDER)
            .finish()
    }
}

impl FsTempFile {
    /// 返回当前临时文件路径（仅在对象存活期间有效）。
    #[must_use]
    pub fn path(&self) -> &Path {
        self.inner.path()
    }

    /// 借用底层同步文件句柄。
    #[must_use]
    pub fn as_file(&self) -> &File {
        self.inner.as_file()
    }

    /// 可变借用底层同步文件句柄以执行读写操作。
    pub fn as_file_mut(&mut self) -> &mut File {
        self.inner.as_file_mut()
    }

    /// 关闭文件句柄并立即删除临时文件，向调用方返回可观察的删除错误。
    pub fn close(self) -> Result<(), FsError> {
        let path = self.inner.path().to_path_buf();
        self.inner.close().map_err(|error| FsError::Io {
            operation: OP_CLOSE_TEMP_FILE,
            path,
            kind: error.kind(),
        })
    }
}

/// 同步受控命名临时目录包装；离开作用域时递归删除，需要观察删除错误时调用 [`Self::close`]。
pub struct FsTempDir {
    /// 底层 `tempfile` 目录句柄。
    inner: TempDir,
}

impl fmt::Debug for FsTempDir {
    /// 调试输出隐藏真实临时目录路径。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FsTempDir")
            .field("path", &REDACTED_PLACEHOLDER)
            .finish()
    }
}

impl FsTempDir {
    /// 返回当前临时目录路径（仅在对象存活期间有效）。
    #[must_use]
    pub fn path(&self) -> &Path {
        self.inner.path()
    }

    /// 关闭并递归删除临时目录自身，向调用方返回可观察的删除错误。
    pub fn close(self) -> Result<(), FsError> {
        let path = self.inner.path().to_path_buf();
        self.inner.close().map_err(|error| FsError::Io {
            operation: OP_CLOSE_TEMP_DIR,
            path,
            kind: error.kind(),
        })
    }
}

/// 使用默认配置创建一个同步受控命名临时文件。
pub fn create_temp_file() -> Result<FsTempFile, FsError> {
    FsTempConfig::new().create_file()
}

/// 使用默认配置创建一个同步受控命名临时目录。
pub fn create_temp_dir() -> Result<FsTempDir, FsError> {
    FsTempConfig::new().create_dir()
}

/// 校验临时对象名称前后缀不含路径分隔符或 NUL 字符。
fn validate_affix(field: &'static str, value: &str) -> Result<(), FsError> {
    if value
        .chars()
        .any(|character| character == '\0' || character == '/' || character == '\\')
    {
        return Err(FsError::InvalidConfig { field });
    }
    Ok(())
}

/// 按配置构造 `tempfile::Builder` 并创建命名临时文件。
fn create_named_temp_file(
    config: &FsTempConfig,
    operation: &'static str,
) -> Result<NamedTempFile, FsError> {
    config.validate_directory(operation)?;
    let mut builder = TempBuilder::new();
    if let Some(prefix) = config.prefix() {
        builder.prefix(prefix);
    }
    if let Some(suffix) = config.suffix() {
        builder.suffix(suffix);
    }
    let result = match config.directory() {
        Some(directory) => builder.tempfile_in(directory),
        None => builder.tempfile(),
    };
    result.map_err(|error| FsError::Io {
        operation,
        path: config.fallback_directory(),
        kind: error.kind(),
    })
}

/// 按配置构造 `tempfile::Builder` 并创建命名临时目录。
fn create_named_temp_dir(
    config: &FsTempConfig,
    operation: &'static str,
) -> Result<TempDir, FsError> {
    config.validate_directory(operation)?;
    let mut builder = TempBuilder::new();
    if let Some(prefix) = config.prefix() {
        builder.prefix(prefix);
    }
    if let Some(suffix) = config.suffix() {
        builder.suffix(suffix);
    }
    let result = match config.directory() {
        Some(directory) => builder.tempdir_in(directory),
        None => builder.tempdir(),
    };
    result.map_err(|error| FsError::Io {
        operation,
        path: config.fallback_directory(),
        kind: error.kind(),
    })
}
