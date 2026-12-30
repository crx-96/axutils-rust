//! 线性化关闭门闩与协作式取消的 Tokio 任务组。

use std::{
    future::Future,
    sync::{Arc, PoisonError, RwLock},
    time::Duration,
};

use tokio::{runtime::Handle, task::JoinHandle, time::timeout};
use tokio_util::{
    sync::CancellationToken,
    task::{TaskTracker, task_tracker::TaskTrackerToken},
};

use crate::{RtError, try_current_handle};

/// [`TaskGroup::shutdown`] 允许的最大优雅关闭等待预算。
const MAX_TASK_GROUP_GRACE: Duration = Duration::from_secs(300);

/// 共享 [`TaskTracker`]、协作式 [`CancellationToken`] 与线性化关闭门闩的任务组。
///
/// 克隆句柄共享同一组内部状态；析构任务组不会自动 abort 尚未完成的任务。
#[derive(Clone, Debug)]
pub struct TaskGroup {
    /// 共享的任务计数、取消令牌与登记门闩。
    inner: Arc<Inner>,
}

/// 任务组内部共享状态。
#[derive(Debug)]
struct Inner {
    /// 跟踪已登记且尚未完全析构的任务，供关闭流程等待。
    tracker: TaskTracker,
    /// 调用方任务主动观察的协作式取消通知令牌。
    cancel: CancellationToken,
    /// `true` 表示已永久关闭登记门闩；使用读写锁允许并发 `spawn` 并与 `close` 线性化。
    gate: RwLock<bool>,
}

/// 确保阻塞闭包在执行结束或取消析构时先释放用户捕获值、后归还跟踪凭证的包装器。
struct BlockingTask<F> {
    /// 用户提供的阻塞闭包；声明在 `token` 之前保证正确的逆序/顺序析构约束。
    callback: F,
    /// 仅在闭包执行完毕或析构结束后释放的跟踪凭证。
    token: TaskTrackerToken,
}

impl<F> BlockingTask<F> {
    /// 执行闭包并在结束或 panic unwind 时按既定顺序归还跟踪凭证。
    fn run<T>(self) -> T
    where
        F: FnOnce() -> T,
    {
        let result = (self.callback)();
        drop(self.token);
        result
    }
}

impl Default for TaskGroup {
    /// 默认创建开放且为空的任务组。
    fn default() -> Self {
        Self::new()
    }
}

impl TaskGroup {
    /// 创建一个开放的任务组，不隐式访问或创建 runtime。
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                tracker: TaskTracker::new(),
                cancel: CancellationToken::new(),
                gate: RwLock::new(false),
            }),
        }
    }

    /// 返回共享的协作式取消令牌克隆。
    pub fn cancellation_token(&self) -> CancellationToken {
        self.inner.cancel.clone()
    }

    /// 返回关闭门闩是否已打开（`true` 表示永久拒绝新任务）。
    pub fn is_closed(&self) -> bool {
        *self
            .inner
            .gate
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// 返回当前跟踪的剩余任务数量快照。
    pub fn remaining_tasks(&self) -> usize {
        self.inner.tracker.len()
    }

    /// 在线性化门闩保护下登记异步任务。
    ///
    /// 任务组已关闭时返回 [`RtError::TaskGroupClosed`]；当前线程不在 runtime 上下文中时返回
    /// [`RtError::RuntimeRequired`]。
    pub fn spawn<F>(&self, future: F) -> Result<JoinHandle<F::Output>, RtError>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let gate = self
            .inner
            .gate
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if *gate {
            return Err(RtError::TaskGroupClosed);
        }
        let handle = Handle::try_current().map_err(|_| RtError::RuntimeRequired)?;
        let tracked = self.inner.tracker.track_future(future);
        // 必须先释放门闩读锁再提交到 handle，防止已关闭 runtime 同步析构用户 future 重入死锁。
        drop(gate);
        Ok(handle.spawn(tracked))
    }

    /// 在线性化门闩保护下向显式 [`Handle`] 登记受跟踪异步任务。
    ///
    /// 适合在非 Tokio 线程中向指定 runtime 提交受任务组管理的后台任务；任务组已关闭时返回
    /// [`RtError::TaskGroupClosed`]。
    pub fn spawn_on<F>(&self, handle: &Handle, future: F) -> Result<JoinHandle<F::Output>, RtError>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let gate = self
            .inner
            .gate
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if *gate {
            return Err(RtError::TaskGroupClosed);
        }
        let tracked = self.inner.tracker.track_future(future);
        drop(gate);
        Ok(handle.spawn(tracked))
    }

    /// 在线性化门闩保护下登记阻塞闭包任务。
    ///
    /// 任务组已关闭时返回 [`RtError::TaskGroupClosed`]；缺少 runtime 时返回
    /// [`RtError::RuntimeRequired`]。
    pub fn spawn_blocking<F, T>(&self, f: F) -> Result<JoinHandle<T>, RtError>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let gate = self
            .inner
            .gate
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if *gate {
            return Err(RtError::TaskGroupClosed);
        }
        let handle = Handle::try_current().map_err(|_| RtError::RuntimeRequired)?;
        let task = BlockingTask {
            callback: f,
            token: self.inner.tracker.token(),
        };
        // 先释放门闩读锁再提交闭包，避免同步析构重入任务组引发死锁。
        drop(gate);
        Ok(handle.spawn_blocking(move || task.run()))
    }

    /// 永久关闭任务组登记门闩；不会主动触发取消令牌。
    pub fn close(&self) {
        let mut gate = self
            .inner
            .gate
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if !*gate {
            *gate = true;
            self.inner.tracker.close();
        }
    }

    /// 广播协作式取消通知，不关闭登记门闩也不 abort 任务。
    pub fn cancel(&self) {
        self.inner.cancel.cancel();
    }

    /// 仅关闭任务组登记门闩（不广播取消令牌），并等待全部在途任务在 `grace` 内自然退出。
    ///
    /// 适用于停机排空或灰度下线阶段，先让已有任务自然收尾而非立即中断；参数与 runtime 校验
    /// 语义与 [`Self::shutdown`] 完全一致。
    pub async fn drain(&self, grace: Duration) -> Result<(), RtError> {
        if grace > MAX_TASK_GROUP_GRACE {
            return Err(RtError::InvalidConfig {
                field: "task_group_grace",
            });
        }
        try_current_handle()?;
        self.close();
        match timeout(grace, self.inner.tracker.wait()).await {
            Ok(()) => Ok(()),
            Err(_) => Err(RtError::TaskGroupShutdownTimeout {
                remaining_tasks: self.remaining_tasks(),
            }),
        }
    }

    /// 执行 `close`、`cancel` 并使用纯 `tokio::time::timeout` 等待全部任务退出。
    ///
    /// `grace` 超过 300 秒时会在不改变任务组状态的前提下返回
    /// `RtError::InvalidConfig { field: "task_group_grace" }`；当前线程不在 Tokio runtime
    /// 上下文中时也会在关闭或取消前提前返回 [`RtError::RuntimeRequired`]；超时未清空时返回
    /// [`RtError::TaskGroupShutdownTimeout`]。
    ///
    /// # Panics
    ///
    /// 由于不再引入 `futures-timer`，本方法依赖调用方 Tokio runtime 的 time driver；
    /// 在未启用 time driver 的 runtime 上调用会 panic。
    pub async fn shutdown(&self, grace: Duration) -> Result<(), RtError> {
        if grace > MAX_TASK_GROUP_GRACE {
            return Err(RtError::InvalidConfig {
                field: "task_group_grace",
            });
        }
        // 在关闭门闩与广播取消之前校验 runtime，避免无 runtime 时半提交状态后在 timeout 处 panic。
        try_current_handle()?;
        self.close();
        self.cancel();
        match timeout(grace, self.inner.tracker.wait()).await {
            Ok(()) => Ok(()),
            Err(_) => Err(RtError::TaskGroupShutdownTimeout {
                remaining_tasks: self.remaining_tasks(),
            }),
        }
    }
}
