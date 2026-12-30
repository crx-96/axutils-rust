//! 单个 Tokio 任务的 RAII 取消守卫。

use std::fmt;

use tokio::task::JoinHandle;

use crate::RtError;

/// 接管单个 Tokio 任务句柄并在析构时请求取消的轻量所有权守卫。
///
/// - 默认在 `Drop` 时调用 [`JoinHandle::abort`] 发出协作取消请求，不会阻塞等待任务退出；
/// - 如需等待结果、主动取消并等待退出，或转交原生 [`JoinHandle`] 所有权，可分别调用
///   [`Self::join`]、[`Self::cancel_and_wait`] 或 [`Self::into_inner`]（调用后解除 `Drop` 中的
///   `abort`）。
#[must_use = "必须持有 TaskGuard，释放它会请求取消任务"]
pub struct TaskGuard<T = ()> {
    /// 被接管的任务句柄；被显式消费前为 `Some`。
    task: Option<JoinHandle<T>>,
}

impl<T> TaskGuard<T> {
    /// 接管已登记任务的句柄，将取消所有权绑定至守卫生命周期。
    pub fn new(task: JoinHandle<T>) -> Self {
        Self { task: Some(task) }
    }

    /// 返回任务是否已退出的瞬时快照。
    ///
    /// 仅发出 abort 请求而调度器尚未推进取消时，仍可能返回 `false`。
    pub fn is_finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// 解除自动取消守卫并返回底层 [`JoinHandle`] 所有权。
    #[must_use]
    pub fn into_inner(mut self) -> JoinHandle<T> {
        self.task.take().expect("TaskGuard 持有有效任务句柄")
    }

    /// 等待任务自然结束并返回结果；异常中止或 panic 映射为脱敏 [`RtError::Join`]。
    ///
    /// 若调用方丢弃返回的 Future，内部已被取出的 `JoinHandle` 不会自动 `abort`（与原生 `JoinHandle`
    /// 一致）；如需析构取消语义，请继续持有 `TaskGuard` 或使用 [`Self::cancel_and_wait`]。
    pub async fn join(mut self) -> Result<T, RtError> {
        let task = self.task.take().expect("TaskGuard 持有有效任务句柄");
        task.await.map_err(|error| RtError::from_join_error(&error))
    }

    /// 立即发出 `abort` 取消请求并异步等待任务真正结束。
    ///
    /// - 任务在取消生效前已正常完成：返回 `Ok(Some(value))`；
    /// - 任务被成功取消退出：返回 `Ok(None)`；
    /// - 任务因 panic 异常退出：返回脱敏 [`RtError::Join`]。
    pub async fn cancel_and_wait(mut self) -> Result<Option<T>, RtError> {
        let task = self.task.take().expect("TaskGuard 持有有效任务句柄");
        task.abort();
        match task.await {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.is_cancelled() => Ok(None),
            Err(error) => Err(RtError::from_join_error(&error)),
        }
    }
}

impl<T> fmt::Debug for TaskGuard<T> {
    /// 仅输出任务是否完成的快照，不要求任务结果类型 `T` 实现 `Debug`。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TaskGuard")
            .field("is_finished", &self.is_finished())
            .finish_non_exhaustive()
    }
}

impl<T> Drop for TaskGuard<T> {
    /// 释放守卫时发出非阻塞 abort 取消请求。
    fn drop(&mut self) {
        if let Some(task) = self.task.as_ref() {
            task.abort();
        }
    }
}
