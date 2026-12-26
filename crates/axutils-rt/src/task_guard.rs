//! 单个 Tokio 任务的 RAII 取消守卫。

use std::fmt;

use tokio::task::JoinHandle;

/// 接管单个 Tokio 任务句柄并在析构时请求取消的轻量所有权守卫。
///
/// `Drop` 会调用 [`JoinHandle::abort`] 发出协作取消请求，但不会阻塞等待任务退出；已开始的
/// `spawn_blocking` 闭包也无法被强行终止。需要等待或读取任务结果时，请直接使用 [`JoinHandle`]。
#[must_use = "必须持有 TaskGuard，释放它会请求取消任务"]
pub struct TaskGuard<T = ()> {
    /// 被接管的任务句柄；释放守卫时对其发出 abort 请求。
    task: JoinHandle<T>,
}

impl<T> TaskGuard<T> {
    /// 接管已登记任务的句柄，将取消所有权绑定至守卫生命周期。
    pub fn new(task: JoinHandle<T>) -> Self {
        Self { task }
    }

    /// 返回任务是否已退出的瞬时快照。
    ///
    /// 仅发出 abort 请求而调度器尚未推进取消时，仍可能返回 `false`。
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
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
        self.task.abort();
    }
}
