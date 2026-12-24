//! 显式 Tokio runtime、任务与关闭信号工具。

use std::{future::Future, time::Duration};

use ::tokio::{runtime::Handle, task::JoinHandle, time::timeout as await_timeout};

mod config;
mod error;
pub(crate) mod facade;
mod shutdown;
mod task_guard;
#[cfg(feature = "task-group")]
mod tasks;

pub use config::{TokioConfig, TokioRuntimeFlavor};
pub use error::TokioError;
pub use shutdown::{TokioShutdownReason, wait_for_shutdown};
pub use task_guard::TokioTaskGuard;
#[cfg(feature = "task-group")]
pub use tasks::TokioTaskGroup;

/// 在当前 Tokio runtime 中登记 `Send` future，供库内受控模块复用而无需经 `TokioUtils` 转发。
pub(crate) fn spawn_in_current<F>(future: F) -> Result<JoinHandle<F::Output>, TokioError>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let handle = Handle::try_current().map_err(|_| TokioError::RuntimeRequired)?;
    Ok(handle.spawn(future))
}

/// 为异步等待附加超时上限，超时后丢弃 future 并映射为 [`TokioError::Timeout`]。
pub(crate) async fn await_with_timeout<F>(
    duration: Duration,
    future: F,
) -> Result<F::Output, TokioError>
where
    F: Future,
{
    await_timeout(duration, future)
        .await
        .map_err(|_| TokioError::Timeout)
}
