//! 基于 `tempfile` 与 `tokio::task::spawn_blocking` 的异步受控临时文件及目录包装。

use std::{
    fmt,
    future::Future,
    path::{Path, PathBuf},
};

use axutils_core::secret::REDACTED_PLACEHOLDER;
use tempfile::{NamedTempFile, TempDir};

use super::{FsTempConfig, create_named_temp_dir, create_named_temp_file};
use crate::{async_ops::run_blocking, error::FsError};

/// 创建异步临时文件操作标识。
const OP_CREATE_TEMP_FILE_ASYNC: &str = "create_temp_file_async";
/// 创建异步临时目录操作标识。
const OP_CREATE_TEMP_DIR_ASYNC: &str = "create_temp_dir_async";
/// 关闭异步临时文件操作标识。
const OP_CLOSE_TEMP_FILE_ASYNC: &str = "close_temp_file_async";
/// 关闭异步临时目录操作标识。
const OP_CLOSE_TEMP_DIR_ASYNC: &str = "close_temp_dir_async";

impl FsTempConfig {
    /// 在调用方 Tokio 运行时中按当前配置创建一个异步受控命名临时文件。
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
}

/// 异步受控命名临时文件包装（统一基于 `tempfile` + `spawn_blocking`，零 `async-tempfile`）。
///
/// - 异步上下文优先调用 [`Self::close_async`] 获取可观察的清理结果；
/// - 若对象直接被同步 `Drop` 或 `close_async` future 被取消，底层 `NamedTempFile` 的 `Drop`
///   会自动兜底删除临时文件，防止磁盘泄漏。
pub struct FsAsyncTempFile {
    /// 底层 `tempfile` 句柄；仅在显式关闭时取出。
    inner: Option<NamedTempFile>,
    /// 缓存的临时文件路径。
    path: PathBuf,
}

impl fmt::Debug for FsAsyncTempFile {
    /// 调试输出隐藏真实临时文件路径。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FsAsyncTempFile")
            .field("path", &REDACTED_PLACEHOLDER)
            .finish()
    }
}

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
pub struct FsAsyncTempDir {
    /// 底层 `tempfile` 目录句柄；仅在显式关闭时取出。
    inner: Option<TempDir>,
    /// 缓存的临时目录路径。
    path: PathBuf,
}

impl fmt::Debug for FsAsyncTempDir {
    /// 调试输出隐藏真实临时目录路径。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FsAsyncTempDir")
            .field("path", &REDACTED_PLACEHOLDER)
            .finish()
    }
}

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

/// 使用默认配置在调用方 Tokio 运行时中创建一个异步受控命名临时文件。
pub fn create_temp_file_async()
-> impl Future<Output = Result<FsAsyncTempFile, FsError>> + Send + 'static {
    FsTempConfig::new().create_file_async()
}

/// 使用默认配置在调用方 Tokio 运行时中创建一个异步受控命名临时目录。
pub fn create_temp_dir_async()
-> impl Future<Output = Result<FsAsyncTempDir, FsError>> + Send + 'static {
    FsTempConfig::new().create_dir_async()
}
