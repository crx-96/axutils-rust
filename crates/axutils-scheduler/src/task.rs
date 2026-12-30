//! 有界任务登记、取消、`runtime::Id` 探测缓存与优雅停机等待。

mod runtime_probe;

use std::{
    collections::HashMap,
    future::Future,
    mem,
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use axutils_rt::{try_current_handle, with_timeout};
use tokio::{
    runtime::{Handle, Runtime},
    sync::Notify,
    task::AbortHandle,
};

use self::runtime_probe::{RuntimeTimeCache, TimeRegistration, probe_time_driver};
use crate::{
    config::{SchedulerConfig, TaskSchedule},
    error::SchedulerError,
    schedule,
};

/// 每个调度器实例领取唯一非零标识，耗尽后 `0` 表示不可再分配。
static NEXT_SCHEDULER_ID: AtomicU64 = AtomicU64::new(1);

/// 无锁分配全局唯一实例标识（`1..=u64::MAX`）。
fn next_scheduler_id() -> Option<u64> {
    let mut current = NEXT_SCHEDULER_ID.load(Ordering::Relaxed);
    loop {
        let next = match current {
            0 => return None,
            u64::MAX => 0,
            id => id + 1,
        };
        match NEXT_SCHEDULER_ID.compare_exchange_weak(
            current,
            next,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(id) => return Some(id),
            Err(observed) => current = observed,
        }
    }
}

/// 仅在签发它的 [`Scheduler`](crate::Scheduler) 实例内有效的任务标识。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TaskId {
    /// 签发此标识的调度器实例标识。
    scheduler_id: u64,
    /// 实例内单调递增的任务序号。
    sequence: u64,
}

/// 调度器共享内部状态（不持有业务回调）。
pub(crate) struct Shared {
    /// 本实例唯一标识；耗尽时为 `None`，注册返回容量错误。
    scheduler_id: Option<u64>,
    /// 关闭状态无锁镜像，供注册路径快速短路。
    shutdown: AtomicBool,
    /// 已预留且尚未完成 `TaskCleanup::drop` 的活跃任务总数，用于 `shutdown_graceful` 等待归零。
    active_tasks: AtomicUsize,
    /// 当 `active_tasks` 降至 `0` 时唤醒所有等待 `shutdown_graceful` 的调用方。
    idle_notify: Notify,
    /// 短临界区注册表锁。
    state: Mutex<State>,
}

/// 调度器注册表可变元数据。
struct State {
    /// 永久关闭标记。
    shutdown: bool,
    /// 允许同时保留的活动登记上限。
    max_tasks: usize,
    /// 下一个分配的任务序号。
    next_task_id: u64,
    /// `None` 为锁外 spawn 期间的占位，`Some` 为已发布取消句柄。
    tasks: HashMap<TaskId, Option<AbortHandle>>,
    /// 显式启用或已探测具备 time driver 的 runtime 缓存。
    runtime_times: RuntimeTimeCache,
}

impl Shared {
    /// 创建空注册表，不启动任何后台线程或任务。
    pub(crate) fn new(config: SchedulerConfig) -> Self {
        Self {
            scheduler_id: next_scheduler_id(),
            shutdown: AtomicBool::new(false),
            active_tasks: AtomicUsize::new(0),
            idle_notify: Notify::new(),
            state: Mutex::new(State {
                shutdown: false,
                max_tasks: config.max_tasks(),
                next_task_id: 1,
                tasks: HashMap::new(),
                runtime_times: RuntimeTimeCache::new(),
            }),
        }
    }

    /// 校验参数与 runtime 后预留容量并在锁外 spawn 任务；失败或完成均自动清理。
    pub(crate) fn register<F, Fut>(
        self: &Arc<Self>,
        schedule: TaskSchedule,
        callback: F,
    ) -> Result<TaskId, SchedulerError>
    where
        F: Fn() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(SchedulerError::Shutdown);
        }
        let validated = schedule::validate(schedule)?;
        self.register_validated(validated, callback)
    }

    /// 注册带独立首次延迟的固定周期任务。
    pub(crate) fn register_interval_with_initial_delay<F, Fut>(
        self: &Arc<Self>,
        initial_delay: Duration,
        period: Duration,
        callback: F,
    ) -> Result<TaskId, SchedulerError>
    where
        F: Fn() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(SchedulerError::Shutdown);
        }
        let validated = schedule::validate_interval_with_initial_delay(initial_delay, period)?;
        self.register_validated(validated, callback)
    }

    /// 在已通过调度参数校验的前提下检查 runtime、预留容量并在锁外 spawn 任务。
    fn register_validated<F, Fut>(
        self: &Arc<Self>,
        validated: schedule::ValidatedSchedule,
        callback: F,
    ) -> Result<TaskId, SchedulerError>
    where
        F: Fn() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let handle = try_current_handle().map_err(|_| SchedulerError::RuntimeRequired)?;
        let task_id = self.reserve_on_runtime(&handle)?;

        // active_tasks 已在 reserve_locked 持锁期间递增，此处立即构造清理守卫确保任意退出路径对称归零。
        let cleanup = TaskCleanup {
            shared: Arc::downgrade(self),
            task_id,
        };

        let task = handle.spawn(async move {
            let _cleanup = cleanup;
            schedule::run(validated, callback).await;
        });
        self.publish(task_id, task.abort_handle());
        drop(task);
        Ok(task_id)
    }

    /// 返回当前尚未完成清理的活动任务数快照。
    pub(crate) fn active_task_count(&self) -> usize {
        self.active_tasks.load(Ordering::Acquire)
    }

    /// 返回调度器是否已进入永久关闭状态。
    pub(crate) fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    /// 判断给定 `task_id` 是否仍在当前调度器的活动登记表中。
    pub(crate) fn is_active(&self, task_id: TaskId) -> bool {
        self.lock().tasks.contains_key(&task_id)
    }

    /// 仅在单元测试验证锁外抢占或并发状态迁移时使用。
    #[cfg(test)]
    fn reserve(&self) -> Result<TaskId, SchedulerError> {
        let mut state = self.lock();
        self.reserve_locked(&mut state)
    }

    /// 在持锁状态下校验关闭、容量上限并插入占位项。
    fn reserve_locked(&self, state: &mut State) -> Result<TaskId, SchedulerError> {
        if state.shutdown {
            return Err(SchedulerError::Shutdown);
        }
        if state.tasks.len() >= state.max_tasks {
            return Err(SchedulerError::TaskLimitExceeded);
        }
        let task_id = TaskId {
            scheduler_id: self.scheduler_id.ok_or(SchedulerError::TaskLimitExceeded)?,
            sequence: state.next_task_id,
        };
        state.next_task_id = state
            .next_task_id
            .checked_add(1)
            .ok_or(SchedulerError::TaskLimitExceeded)?;
        state.tasks.insert(task_id, None);
        // 必须在持有 state 锁期间递增 active_tasks，防止并发 shutdown_graceful 先取走占位并误判归零。
        self.active_tasks.fetch_add(1, Ordering::AcqRel);
        Ok(task_id)
    }

    /// 仅回填仍存在的占位；若已被取消/关闭移除，则在锁外立刻 abort 新句柄。
    fn publish(&self, task_id: TaskId, abort: AbortHandle) {
        let mut state = self.lock();
        if let Some(slot) = state.tasks.get_mut(&task_id) {
            *slot = Some(abort);
        } else {
            drop(state);
            abort.abort();
        }
    }

    /// 移除单个登记并在锁外发出取消请求，返回是否实际移除了活动任务。
    pub(crate) fn cancel(&self, task_id: TaskId) -> bool {
        let removed = self.lock().tasks.remove(&task_id);
        match removed {
            Some(abort) => {
                if let Some(abort) = abort {
                    abort.abort();
                }
                true
            }
            None => false,
        }
    }

    /// 原子关闭注册表并在锁外取消全部登记任务。
    pub(crate) fn shutdown(&self) {
        let tasks = {
            let mut state = self.lock();
            state.shutdown = true;
            self.shutdown.store(true, Ordering::Release);
            mem::take(&mut state.tasks)
        };
        for abort in tasks.into_values().flatten() {
            abort.abort();
        }
    }

    /// 关闭调度器并等待全部活跃任务完成 [`TaskCleanup::drop`] 或达到超时预算。
    pub(crate) async fn shutdown_graceful(&self, timeout: Duration) -> bool {
        self.shutdown();
        if self.active_tasks.load(Ordering::Acquire) == 0 {
            return true;
        }

        let wait_idle = async {
            loop {
                // 先注册通知再读取计数，杜绝 check-then-wait 丢失唤醒竞态。
                let notified = self.idle_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.active_tasks.load(Ordering::Acquire) == 0 {
                    return;
                }
                notified.await;
            }
        };

        with_timeout(timeout, wait_idle).await.is_ok()
    }

    /// 在显式启用 time driver 的 runtime 作用域内登记其 `Id`，退出前自动移除。
    pub(crate) fn with_enabled_time<T>(
        &self,
        runtime: &Runtime,
        run: impl FnOnce(&Runtime) -> T,
    ) -> T {
        let id = runtime.handle().id();
        let inserted = self.lock().runtime_times.insert_timed(id);
        let _registration = TimeRegistration::new(self, id, inserted);
        run(runtime)
    }

    /// 校验当前 runtime 计时能力并完成占位；优先命中显式登记或有界探测缓存避免重复 `catch_unwind`。
    fn reserve_on_runtime(&self, handle: &Handle) -> Result<TaskId, SchedulerError> {
        let runtime_id = handle.id();
        {
            let mut state = self.lock();
            if state.shutdown {
                return Err(SchedulerError::Shutdown);
            }
            if state.runtime_times.is_known(&runtime_id) {
                return self.reserve_locked(&mut state);
            }
        }

        // 未命中缓存时在锁外执行一次探测，避免把可能触发 panic/catch_unwind 的逻辑放进临界区。
        if !probe_time_driver() {
            return Err(SchedulerError::RuntimeRequired);
        }

        let mut state = self.lock();
        if state.shutdown {
            return Err(SchedulerError::Shutdown);
        }
        state.runtime_times.cache_probed(runtime_id);
        self.reserve_locked(&mut state)
    }

    /// 获取内部状态锁；中毒后仍允许尽力清理与关闭。
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
}

/// 任务退出清理守卫；无论正常完成、取消、panic 还是拒绝接纳均保证对称释放登记与活跃计数。
struct TaskCleanup {
    /// 弱引用防止任务延长调度器实例寿命。
    shared: Weak<Shared>,
    /// 本任务独占标识。
    task_id: TaskId,
}

impl Drop for TaskCleanup {
    /// 移除登记项并在最后一个活跃任务退出时唤醒 `shutdown_graceful`。
    fn drop(&mut self) {
        if let Some(shared) = self.shared.upgrade() {
            let removed = shared.lock().tasks.remove(&self.task_id);
            drop(removed);
            if shared.active_tasks.fetch_sub(1, Ordering::AcqRel) == 1 {
                shared.idle_notify.notify_waiters();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{future, sync::mpsc, thread, time::Duration};

    use tokio::runtime::Builder as RuntimeBuilder;

    use super::*;

    #[test]
    fn task_id_overflow_does_not_consume_capacity() {
        let shared = Shared::new(SchedulerConfig::new(1).unwrap());
        shared.lock().next_task_id = u64::MAX;
        assert_eq!(shared.reserve(), Err(SchedulerError::TaskLimitExceeded));
        assert!(shared.lock().tasks.is_empty());
    }

    #[test]
    fn prepublication_completion_cancel_and_shutdown_do_not_restore_capacity() {
        for action in 0..3 {
            let shared = Arc::new(Shared::new(SchedulerConfig::new(1).unwrap()));
            let task_id = shared.reserve().unwrap();
            assert_eq!(shared.reserve(), Err(SchedulerError::TaskLimitExceeded));
            match action {
                0 => drop(TaskCleanup {
                    shared: Arc::downgrade(&shared),
                    task_id,
                }),
                1 => {
                    assert!(shared.cancel(task_id));
                    shared.active_tasks.fetch_sub(1, Ordering::AcqRel);
                }
                _ => {
                    shared.shutdown();
                    shared.active_tasks.fetch_sub(1, Ordering::AcqRel);
                }
            }
            let runtime = RuntimeBuilder::new_current_thread().build().unwrap();
            let task = runtime.spawn(future::pending::<()>());
            shared.publish(task_id, task.abort_handle());
            assert!(shared.lock().tasks.is_empty());
            assert!(runtime.block_on(task).unwrap_err().is_cancelled());
            if action != 2 {
                assert!(shared.reserve().is_ok());
            }
        }
    }

    #[test]
    fn synchronous_task_drop_can_reenter_registry_after_reservation() {
        struct Reenter(Arc<Shared>);
        impl Drop for Reenter {
            fn drop(&mut self) {
                self.0.shutdown();
            }
        }

        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let shared = Arc::new(Shared::new(SchedulerConfig::new(1).unwrap()));
            let id = shared.reserve().unwrap();
            let runtime = RuntimeBuilder::new_current_thread().build().unwrap();
            let handle = runtime.handle().clone();
            drop(runtime);
            let reenter = Reenter(Arc::clone(&shared));
            let cleanup = TaskCleanup {
                shared: Arc::downgrade(&shared),
                task_id: id,
            };
            let task = handle.spawn(async move {
                let _reenter = reenter;
                let _cleanup = cleanup;
                future::pending::<()>().await;
            });
            shared.publish(id, task.abort_handle());
            assert!(shared.lock().tasks.is_empty());
            assert_eq!(shared.active_tasks.load(Ordering::Acquire), 0);
            tx.send(()).unwrap();
        });
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        worker.join().unwrap();
    }
}
