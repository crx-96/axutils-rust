//! 有界并发异步图片校验池（受 `async` feature 控制）。

use std::{fmt, fs::File, sync::Arc};

use axutils_rt::{RtError, has_runtime, spawn_blocking};
use tokio::{sync::Semaphore, task::JoinError};

use crate::{
    error::ImageValidationError,
    types::{ImageFormat, ImageLimits, ValidatedImageInfo},
    validator::validate_image_file,
};

/// 共享有界并发许可的异步图片校验池。
///
/// 克隆后的实例共享同一底层 [`Semaphore`]，用于在高并发上传场景下限制同时执行的 CPU/内存
/// 密集型 blocking 图片解码数量：
/// - 等待许可期间若外部取消 future，会立即放弃排队并释放已归还许可及文件句柄；
/// - 一旦获取许可并进入 `spawn_blocking`，许可所有权随闭包移入阻塞线程，即使外层请求取消或
///   future 被 drop，许可也会在后台解码结束后自动释放，防止后台并发无限累积。
#[derive(Clone)]
pub struct ImageValidationPool {
    admission: Arc<Semaphore>,
    max_concurrency: usize,
}

impl ImageValidationPool {
    /// 创建最大并发数为 `max_concurrency` 的异步图片校验池。
    ///
    /// # Errors
    ///
    /// 当 `max_concurrency == 0` 或超过 `tokio::sync::Semaphore::MAX_PERMITS` 时返回
    /// [`ImageValidationError::InvalidConfig`]（`is_client_error() == false`）。
    pub fn new(max_concurrency: usize) -> Result<Self, ImageValidationError> {
        if max_concurrency == 0 || max_concurrency > Semaphore::MAX_PERMITS {
            return Err(ImageValidationError::InvalidConfig {
                field: "max_concurrency",
            });
        }
        Ok(Self {
            admission: Arc::new(Semaphore::new(max_concurrency)),
            max_concurrency,
        })
    }

    /// 返回当前池配置的最大并发解码数。
    pub const fn max_concurrency(&self) -> usize {
        self.max_concurrency
    }

    /// 返回当前立即可用的并发许可数快照。
    pub fn available_permits(&self) -> usize {
        self.admission.available_permits()
    }

    /// 在有界并发许可保护下，于 Tokio blocking 线程池上异步校验图片文件。
    ///
    /// # Errors
    ///
    /// - 当前线程不在 Tokio runtime 上下文中时返回 [`ImageValidationError::RuntimeRequired`]；
    /// - 并发准入信号量意外不可用或阻塞任务异常终止时返回对应服务端错误；
    /// - 图片内容校验失败时透传 [`validate_image_file`] 的 [`ImageValidationError`]。
    pub async fn validate_file(
        &self,
        file: File,
        allowed: Vec<ImageFormat>,
        limits: ImageLimits,
    ) -> Result<ValidatedImageInfo, ImageValidationError> {
        // 先检测 runtime 上下文，避免在无 runtime 执行器中误阻塞于信号量等待队列。
        if !has_runtime() {
            return Err(ImageValidationError::RuntimeRequired);
        }

        let permit = Arc::clone(&self.admission)
            .acquire_owned()
            .await
            .map_err(|_| ImageValidationError::PoolUnavailable)?;

        let handle = spawn_blocking(move || {
            let _permit = permit;
            validate_image_file(&file, &allowed, &limits)
        })
        .map_err(map_rt_error)?;

        handle.await.map_err(map_join_error)?
    }
}

impl fmt::Debug for ImageValidationPool {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ImageValidationPool")
            .field("max_concurrency", &self.max_concurrency)
            .field("available_permits", &self.admission.available_permits())
            .finish()
    }
}

/// 将 `axutils-rt` 的调度错误映射为脱敏图片校验错误。
fn map_rt_error(error: RtError) -> ImageValidationError {
    match error {
        RtError::RuntimeRequired => ImageValidationError::RuntimeRequired,
        RtError::Join { cancelled, panic } => ImageValidationError::TaskJoin { cancelled, panic },
        _ => ImageValidationError::PoolUnavailable,
    }
}

/// 将 Tokio `JoinError` 脱敏为取消/panic 布尔摘要，绝不泄露 panic 载荷。
fn map_join_error(error: JoinError) -> ImageValidationError {
    ImageValidationError::TaskJoin {
        cancelled: error.is_cancelled(),
        panic: error.is_panic(),
    }
}
