//! [`GlobalCell`] 纯标准库同步与异步单飞惰性初始化门闩实现。

use std::{
    future::Future,
    mem,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker},
};

use super::{GlobalCell, read_unpoisoned, write_unpoisoned};

/// 异步惰性单飞初始化门闩的内部状态机。
pub(super) enum InitState {
    /// 当前没有进行中的异步初始化任务。
    Idle,
    /// 已有单个领导者正在执行异步初始化；竞争者在 `waiters` 中登记等待唤醒。
    Initializing {
        /// 等待领导者结束或取消的异步任务唤醒器列表。
        waiters: Vec<Waker>,
    },
}

impl<T: Send + Sync + 'static> GlobalCell<T> {
    /// 同步惰性单飞初始化并获取共享实例。
    ///
    /// - 若当前已存在局部作用域覆盖或全局槽已初始化，直接返回现有实例，不调用 `init`；
    /// - 多个线程（或与 [`Self::get_or_try_init_async`] 并发）同时发现未初始化时，仅有一个
    ///   领导者执行 `init()`（锁外执行，避免持内部门闩/槽位锁阻塞其他线程；注意 `init` 闭包内
    ///   不得重入调用同一槽位的 `get_or_try_init` 否则会自锁），其余同步线程通过条件变量等待；
    /// - 若领导者返回 `Err(e)` 或发生 panic，RAII 守卫会立即复位门闩并唤醒所有同步与异步等待者，
    ///   使后续调用方能够无缝接棒重试。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_core::cell::GlobalCell;
    ///
    /// let cell: GlobalCell<u32> = GlobalCell::new();
    /// let value = cell.get_or_try_init(|| Ok::<_, &'static str>(42)).unwrap();
    /// assert_eq!(*value, 42);
    /// ```
    pub fn get_or_try_init<F, E>(&self, init: F) -> Result<Arc<T>, E>
    where
        F: FnOnce() -> Result<T, E>,
    {
        if let Ok(existing) = self.get() {
            return Ok(existing);
        }

        {
            let mut gate = lock_unpoisoned(&self.init_gate);
            loop {
                if let Some(existing) = read_unpoisoned(&self.slot).as_ref().map(Arc::clone) {
                    return Ok(existing);
                }
                match &*gate {
                    InitState::Idle => {
                        *gate = InitState::Initializing {
                            waiters: Vec::new(),
                        };
                        break;
                    }
                    InitState::Initializing { .. } => {
                        gate = self
                            .init_condvar
                            .wait(gate)
                            .unwrap_or_else(PoisonError::into_inner);
                    }
                }
            }
        }

        let leader_guard = InitLeaderGuard { cell: self };
        let value = init()?;

        let shared = {
            let mut slot = write_unpoisoned(&self.slot);
            Arc::clone(slot.get_or_insert_with(|| Arc::new(value)))
        };
        drop(leader_guard);
        Ok(shared)
    }

    /// 异步惰性单飞初始化并获取共享实例。
    ///
    /// - 若当前已存在局部作用域覆盖或全局槽已初始化，直接返回现有实例，不调用 `init`；
    /// - 多个并发任务同时发现未初始化时，仅有一个领导者任务执行 `init()`，其余任务通过纯标准库
    ///   [`Waker`] 队列挂起等待（全程不持锁跨越 `.await`，也不依赖任何特定异步运行时）；
    /// - 若领导者返回 `Err(e)`、发生 panic 或其 Future 被外部取消丢弃，RAII 守卫会立即复位状态
    ///   并唤醒等待者，使后续任务能够无缝接棒重试，绝不死锁。
    pub async fn get_or_try_init_async<F, Fut, E>(&self, init: F) -> Result<Arc<T>, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        let mut init = Some(init);

        loop {
            // 先走快路径：命中局部覆盖或已有全局值时直接返回。
            if let Ok(existing) = self.get() {
                return Ok(existing);
            }

            // 进入单飞门闩争抢领导权，临界区内只检查状态与切换枚举，不执行异步逻辑。
            let became_leader = {
                let mut gate = lock_unpoisoned(&self.init_gate);
                if let Some(existing) = read_unpoisoned(&self.slot).as_ref().map(Arc::clone) {
                    return Ok(existing);
                }
                match &*gate {
                    InitState::Idle => {
                        *gate = InitState::Initializing {
                            waiters: Vec::new(),
                        };
                        true
                    }
                    InitState::Initializing { .. } => false,
                }
            };

            if became_leader {
                // 守卫确保无论成功、失败、panic 还是 Future 被取消，都能复位门闩并唤醒等待者。
                let leader_guard = InitLeaderGuard { cell: self };
                let factory = init.take().expect("每个调用最多成为一次异步初始化领导者");
                let value = factory().await?;

                // 先落盘全局槽，再释放守卫唤醒等待者，保证被唤醒任务立即可见新值。
                let shared = {
                    let mut slot = write_unpoisoned(&self.slot);
                    Arc::clone(slot.get_or_insert_with(|| Arc::new(value)))
                };
                drop(leader_guard);
                return Ok(shared);
            }

            // 未抢到领导权时等待当前领导者结束，然后重新进入循环检查结果或接棒。
            WaitInitFuture { cell: self }.await;
        }
    }
}

/// 异步单飞初始化领导者的 RAII 清理守卫。
struct InitLeaderGuard<'a, T> {
    /// 所属全局槽引用。
    cell: &'a GlobalCell<T>,
}

impl<T> Drop for InitLeaderGuard<'_, T> {
    /// 将门闩复位为 [`InitState::Idle`] 并在锁外批量唤醒所有等待者。
    fn drop(&mut self) {
        let waiters = {
            let mut gate = lock_unpoisoned(&self.cell.init_gate);
            match mem::replace(&mut *gate, InitState::Idle) {
                InitState::Idle => Vec::new(),
                InitState::Initializing { waiters } => waiters,
            }
        };
        self.cell.init_condvar.notify_all();
        for waker in waiters {
            waker.wake();
        }
    }
}

/// 等待当前异步初始化领导者结束的纯标准库 Future。
struct WaitInitFuture<'a, T> {
    /// 所属全局槽引用。
    cell: &'a GlobalCell<T>,
}

impl<T> Future for WaitInitFuture<'_, T> {
    type Output = ();

    /// 检查门闩状态：已复位则立即就绪，否则登记去重后的 `Waker` 挂起。
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut gate = lock_unpoisoned(&self.cell.init_gate);
        match &mut *gate {
            InitState::Idle => Poll::Ready(()),
            InitState::Initializing { waiters } => {
                if !waiters
                    .iter()
                    .any(|existing| existing.will_wake(cx.waker()))
                {
                    waiters.push(cx.waker().clone());
                }
                Poll::Pending
            }
        }
    }
}

/// 获取互斥锁并在发生锁中毒时恢复内部状态。
fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
