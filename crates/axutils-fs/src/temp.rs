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

#[cfg(feature = "async")]
use std::future::Future;

use axutils_core::secret::REDACTED_PLACEHOLDER;
use tempfile::{Builder as TempBuilder, NamedTempFile, TempDir};

use crate::error::FsError;

#[cfg(feature = "async")]
use crate::async_ops::run_blocking;

/// 创建同步临时文件操作标识。
const OP_CREATE_TEMP_FILE: &str = "create_temp_file";
/// 创建同步临时目录操作标识。
const OP_CREATE_TEMP_DIR: &str = "create_temp_dir";
/// 关闭同步临时文件操作标识。
const OP_CLOSE_TEMP_FILE: &str = "close_temp_file";
/// 关闭同步临时目录操作标识。
const OP_CLOSE_TEMP_DIR: &str = "close_temp_dir";

#[cfg(feature = "async")]
/// 创建异步临时文件操作标识。
const OP_CREATE_TEMP_FILE_ASYNC: &str = "create_temp_file_async";
#[cfg(feature = "async")]
/// 创建异步临时目录操作标识。
const OP_CREATE_TEMP_DIR_ASYNC: &str = "create_temp_dir_async";
#[cfg(feature = "async")]
/// 关闭异步临时文件操作标识。
const OP_CLOSE_TEMP_FILE_ASYNC: &str = "close_temp_file_async";
#[cfg(feature = "async")]
/// 关闭异步临时目录操作标识。
const OP_CLOSE_TEMP_DIR_ASYNC: &str = "close_temp_dir_async";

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

    /// 在调用方 Tokio 运行时中按当前配置创建一个异步受控命名临时文件。
    #[cfg(feature = "async")]
    pub fn create_file_async(
        &self,
    ) -> impl Future<Output = Result<FsAsyncTempFile, FsError>> + Send + 'static + use<> {
        let config = self.clone();
        async move {
            let inner = run_blocking(OP_CREATE_TEMP_FILE_ASYNC, move || {
                create_named_temp_file(&config, OP_CREATE_TEMP_FILE_ASYNC)
            })
            .await?;
            let path = inner.path().to_path_buf();
            Ok(FsAsyncTempFile {
                inner: Some(inner),
                path,
            })
        }
    }

    /// 在调用方 Tokio 运行时中按当前配置创建一个异步受控命名临时目录。
    #[cfg(feature = "async")]
    pub fn create_dir_async(
        &self,
    ) -> impl Future<Output = Result<FsAsyncTempDir, FsError>> + Send + 'static + use<> {
        let config = self.clone();
        async move {
            let inner = run_blocking(OP_CREATE_TEMP_DIR_ASYNC, move || {
                create_named_temp_dir(&config, OP_CREATE_TEMP_DIR_ASYNC)
            })
            .await?;
            let path = inner.path().to_path_buf();
            Ok(FsAsyncTempDir {
                inner: Some(inner),
                path,
            })
        }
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

/// 异步受控命名临时文件包装（统一基于 `tempfile` + `spawn_blocking`，零 `async-tempfile`）。
///
/// - 异步上下文优先调用 [`Self::close_async`] 获取可观察的清理结果；
/// - 若对象直接被同步 `Drop` 或 `close_async` future 被取消，底层 `NamedTempFile` 的 `Drop`
///   会自动兜底删除临时文件，防止磁盘泄漏。
#[cfg(feature = "async")]
pub struct FsAsyncTempFile {
    /// 底层 `tempfile` 句柄；仅在显式关闭时取出。
    inner: Option<NamedTempFile>,
    /// 缓存的临时文件路径。
    path: PathBuf,
}

#[cfg(feature = "async")]
impl fmt::Debug for FsAsyncTempFile {
    /// 调试输出隐藏真实临时文件路径。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FsAsyncTempFile")
            .field("path", &REDACTED_PLACEHOLDER)
            .finish()
    }
}

#[cfg(feature = "async")]
impl FsAsyncTempFile {
    /// 返回当前临时文件路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        self.path.as_path()
    }

    /// 同步关闭并删除临时文件，向调用方返回可观察的删除错误。
    pub fn close(mut self) -> Result<(), FsError> {
        let Some(inner) = self.inner.take() else {
            return Ok(());
        };
        let path = self.path;
        inner.close().map_err(|error| FsError::Io {
            operation: OP_CLOSE_TEMP_FILE_ASYNC,
            path,
            kind: error.kind(),
        })
    }

    /// 在调用方 Tokio 运行时中通过 `spawn_blocking` 异步关闭并删除临时文件。
    ///
    /// 若当前不在 Tokio 运行时中，返回 [`FsError::RuntimeRequired`]（对象析构仍会自动清理）。
    pub fn close_async(mut self) -> impl Future<Output = Result<(), FsError>> + Send + 'static {
        let inner = self.inner.take();
        let path = self.path;
        async move {
            let Some(inner) = inner else {
                return Ok(());
            };
            run_blocking(OP_CLOSE_TEMP_FILE_ASYNC, move || {
                inner.close().map_err(|error| FsError::Io {
                    operation: OP_CLOSE_TEMP_FILE_ASYNC,
                    path,
                    kind: error.kind(),
                })
            })
            .await
        }
    }
}

/// 异步受控命名临时目录包装（统一基于 `tempfile` + `spawn_blocking`，零 `async-tempfile`）。
#[cfg(feature = "async")]
pub struct FsAsyncTempDir {
    /// 底层 `tempfile` 目录句柄；仅在显式关闭时取出。
    inner: Option<TempDir>,
    /// 缓存的临时目录路径。
    path: PathBuf,
}

#[cfg(feature = "async")]
impl fmt::Debug for FsAsyncTempDir {
    /// 调试输出隐藏真实临时目录路径。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FsAsyncTempDir")
            .field("path", &REDACTED_PLACEHOLDER)
            .finish()
    }
}

#[cfg(feature = "async")]
impl FsAsyncTempDir {
    /// 返回当前临时目录路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        self.path.as_path()
    }

    /// 同步关闭并递归删除临时目录，向调用方返回可观察的删除错误。
    pub fn close(mut self) -> Result<(), FsError> {
        let Some(inner) = self.inner.take() else {
            return Ok(());
        };
        let path = self.path;
        inner.close().map_err(|error| FsError::Io {
            operation: OP_CLOSE_TEMP_DIR_ASYNC,
            path,
            kind: error.kind(),
        })
    }

    /// 在调用方 Tokio 运行时中通过 `spawn_blocking` 异步关闭并递归删除临时目录。
    pub fn close_async(mut self) -> impl Future<Output = Result<(), FsError>> + Send + 'static {
        let inner = self.inner.take();
        let path = self.path;
        async move {
            let Some(inner) = inner else {
                return Ok(());
            };
            run_blocking(OP_CLOSE_TEMP_DIR_ASYNC, move || {
                inner.close().map_err(|error| FsError::Io {
                    operation: OP_CLOSE_TEMP_DIR_ASYNC,
                    path,
                    kind: error.kind(),
                })
            })
            .await
        }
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

/// 使用默认配置在调用方 Tokio 运行时中创建一个异步受控命名临时文件。
#[cfg(feature = "async")]
pub fn create_temp_file_async()
-> impl Future<Output = Result<FsAsyncTempFile, FsError>> + Send + 'static {
    FsTempConfig::new().create_file_async()
}

/// 使用默认配置在调用方 Tokio 运行时中创建一个异步受控命名临时目录。
#[cfg(feature = "async")]
pub fn create_temp_dir_async()
-> impl Future<Output = Result<FsAsyncTempDir, FsError>> + Send + 'static {
    FsTempConfig::new().create_dir_async()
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
