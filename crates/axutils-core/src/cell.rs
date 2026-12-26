//! 纯标准库、零 Tokio 依赖的可替换与可作用域覆盖全局槽 [`GlobalCell`]。
//!
//! 相比不可逆的 [`std::sync::OnceLock`]，[`GlobalCell`] 支持：
//! - 显式初始化 [`GlobalCell::init`]、热替换 [`GlobalCell::replace`] 与卸载清零 [`GlobalCell::take`]；
//! - 基于 `std::sync::Mutex<InitState> + Vec<Waker>` 的纯标准库异步单飞惰性初始化
//!   [`GlobalCell::get_or_try_init_async`]；
//! - 基于 `thread_local!` 覆盖栈的同步 [`GlobalCell::with_scoped`] 与异步
//!   [`GlobalCell::with_scoped_async`] 隔离作用域，让测试和局部上下文无需竞争进程级单例。

use std::{
    any::Any,
    cell::RefCell,
    error::Error,
    fmt,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context, Poll, Waker},
};

use crate::error::{ErrorCategory, ErrorMeta};

/// 为每个启用过作用域覆盖的 [`GlobalCell`] 分配进程内唯一非零标识。
static NEXT_SCOPE_ID: AtomicU64 = AtomicU64::new(1);

/// 为每次作用域覆盖压栈分配唯一令牌，支持嵌套及异常交错释放时精准移除。
static NEXT_SCOPE_TOKEN: AtomicU64 = AtomicU64::new(1);

/// 线程局部作用域覆盖栈中的单条记录。
struct ScopedEntry {
    /// 目标 [`GlobalCell`] 的唯一标识。
    cell_id: u64,
    /// 本次覆盖压栈的唯一令牌。
    token: u64,
    /// 类型擦除后的共享覆盖值，读取时按具体 `T` 向下转型。
    value: Arc<dyn Any + Send + Sync>,
}

thread_local! {
    /// 当前线程活跃的作用域覆盖栈；栈顶优先，支持同槽嵌套与多槽共存。
    static SCOPED_OVERRIDES: RefCell<Vec<ScopedEntry>> = const { RefCell::new(Vec::new()) };
}

/// 异步惰性单飞初始化门闩的内部状态机。
enum InitState {
    /// 当前没有进行中的异步初始化任务。
    Idle,
    /// 已有单个领导者正在执行异步初始化；竞争者在 `waiters` 中登记等待唤醒。
    Initializing {
        /// 等待领导者结束或取消的异步任务唤醒器列表。
        waiters: Vec<Waker>,
    },
}

/// [`GlobalCell`] 访问或初始化失败的独立状态错误。
///
/// 全局单例生命周期错误统一收口于本类型，不再污染各业务领域的错误枚举。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub enum GlobalError {
    /// 全局槽尚未初始化且当前执行上下文未设置局部覆盖。
    NotInitialized,
    /// 全局槽已存在值，重复调用 [`GlobalCell::init`] 被拒绝。
    AlreadyInitialized,
}

impl fmt::Display for GlobalError {
    /// 输出脱敏的全局槽状态说明，不泄露业务类型或配置值。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::NotInitialized => "全局实例尚未初始化",
            Self::AlreadyInitialized => "全局实例已初始化，不能重复初始化",
        };
        formatter.write_str(message)
    }
}

impl Error for GlobalError {}

impl ErrorMeta for GlobalError {
    /// 将未初始化归类为配置契约问题，将重复初始化归类为状态冲突。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::NotInitialized => ErrorCategory::Config,
            Self::AlreadyInitialized => ErrorCategory::Conflict,
        }
    }

    /// 返回稳定脱敏错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::NotInitialized => "global_not_initialized",
            Self::AlreadyInitialized => "global_already_initialized",
        }
    }

    /// 全局生命周期状态错误默认不可自动重试。
    fn is_retryable(&self) -> bool {
        false
    }
}

/// 支持卸载、热替换、异步单飞初始化与局部作用域覆盖的全局共享槽。
///
/// 可在 `static` 中通过 [`Self::new`] 常量初始化。生产热路径未启用任何局部覆盖时，
/// [`Self::get`] 仅执行一次轻量原子检查即可跳过线程局部变量访问，直接读取全局 [`RwLock`]。
pub struct GlobalCell<T> {
    /// 进程级全局共享值槽位。
    slot: RwLock<Option<Arc<T>>>,
    /// 异步单飞初始化门闩，仅协调并发初始化竞争，不跨越 `.await` 持锁。
    init_gate: Mutex<InitState>,
    /// 惰性分配的槽位唯一标识；`0` 表示从未参与局部作用域覆盖。
    scope_id: AtomicU64,
    /// 当前进程中针对本槽位处于活跃状态的作用域覆盖数量。
    scoped_active: AtomicUsize,
}

impl<T> fmt::Debug for GlobalCell<T> {
    /// 仅展示初始化状态与活跃覆盖计数，绝不锁定写路径或泄露内部敏感值。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let initialized = match self.slot.try_read() {
            Ok(guard) => Some(guard.is_some()),
            Err(_) => None,
        };
        formatter
            .debug_struct("GlobalCell")
            .field("initialized", &initialized)
            .field("scoped_active", &self.scoped_active.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl<T> Default for GlobalCell<T> {
    /// 创建一个空的 [`GlobalCell`]。
    fn default() -> Self {
        Self::new()
    }
}

impl<T> GlobalCell<T> {
    /// 在编译期创建一个未初始化的空 [`GlobalCell`]。
    pub const fn new() -> Self {
        Self {
            slot: RwLock::new(None),
            init_gate: Mutex::new(InitState::Idle),
            scope_id: AtomicU64::new(0),
            scoped_active: AtomicUsize::new(0),
        }
    }
}

impl<T: Send + Sync + 'static> GlobalCell<T> {
    /// 一次性初始化进程级全局槽；若槽位已有值则返回 [`GlobalError::AlreadyInitialized`]。
    ///
    /// 该操作始终作用于进程级全局槽，不受当前线程的 [`Self::with_scoped`] 临时覆盖影响。
    pub fn init(&self, value: T) -> Result<Arc<T>, GlobalError> {
        let mut guard = write_unpoisoned(&self.slot);
        if guard.is_some() {
            return Err(GlobalError::AlreadyInitialized);
        }
        let shared = Arc::new(value);
        *guard = Some(Arc::clone(&shared));
        Ok(shared)
    }

    /// 获取当前执行上下文可见的共享实例引用。
    ///
    /// 若当前线程存在针对本槽位的局部作用域覆盖（由 [`Self::with_scoped`] 或
    /// [`Self::with_scoped_async`] 建立），优先返回最内层覆盖值；否则读取进程级全局槽，
    /// 未初始化时返回 [`GlobalError::NotInitialized`]。
    pub fn get(&self) -> Result<Arc<T>, GlobalError> {
        // 未激活任何局部覆盖时直接跳过 TLS 查找，保持生产热路径零额外开销。
        if self.scoped_active.load(Ordering::Acquire) > 0
            && let Some(scoped) = self.lookup_scoped()
        {
            return Ok(scoped);
        }

        let guard = read_unpoisoned(&self.slot);
        guard
            .as_ref()
            .map(Arc::clone)
            .ok_or(GlobalError::NotInitialized)
    }

    /// 判断当前执行上下文是否已可读取到有效实例（含局部覆盖或全局槽）。
    pub fn is_initialized(&self) -> bool {
        if self.scoped_active.load(Ordering::Acquire) > 0 && self.lookup_scoped().is_some() {
            return true;
        }
        read_unpoisoned(&self.slot).is_some()
    }

    /// 以新值热替换进程级全局槽，并返回先前持有的旧实例（若存在）。
    ///
    /// 正在使用旧 [`Arc<T>`] 的调用方可平滑完成当前操作，不会中断；新请求将立即观察到新值。
    pub fn replace(&self, value: T) -> Option<Arc<T>> {
        let mut guard = write_unpoisoned(&self.slot);
        guard.replace(Arc::new(value))
    }

    /// 显式卸载并清空进程级全局槽，返回原有实例以便调用方执行资源清理或析构。
    pub fn take(&self) -> Option<Arc<T>> {
        let mut guard = write_unpoisoned(&self.slot);
        guard.take()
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

    /// 在当前线程同步闭包作用域内临时覆盖本槽位的返回值，不影响其他线程与全局槽。
    ///
    /// 支持嵌套调用（内层覆盖外层）；闭包正常返回或 panic unwind 时均由 RAII 守卫自动恢复。
    pub fn with_scoped<R>(&self, temp: T, f: impl FnOnce() -> R) -> R {
        let _guard = self.enter_scoped(Arc::new(temp));
        f()
    }

    /// 在异步 Future 执行期间以局部作用域临时覆盖本槽位的返回值，且与其他并发任务完全隔离。
    ///
    /// 每次 `Future::poll` 进入前压入当前线程局部覆盖栈，poll 返回或 unwind 时立即弹出，
    /// 因此跨线程迁移或同线程多任务交替轮询均不会串味。
    pub async fn with_scoped_async<F>(&self, temp: T, fut: F) -> F::Output
    where
        F: Future,
    {
        ScopedFuture {
            cell: self,
            scoped: Arc::new(temp),
            future: Box::pin(fut),
        }
        .await
    }

    /// 惰性获取或分配本槽位的唯一非零作用域标识。
    fn ensure_scope_id(&self) -> u64 {
        let current = self.scope_id.load(Ordering::Relaxed);
        if current != 0 {
            return current;
        }
        let candidate = NEXT_SCOPE_ID.fetch_add(1, Ordering::Relaxed);
        match self
            .scope_id
            .compare_exchange(0, candidate, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => candidate,
            Err(existing) => existing,
        }
    }

    /// 在当前线程局部覆盖栈中自顶向下查找本槽位的最新覆盖值。
    fn lookup_scoped(&self) -> Option<Arc<T>> {
        let cell_id = self.scope_id.load(Ordering::Acquire);
        if cell_id == 0 {
            return None;
        }
        SCOPED_OVERRIDES.with(|stack| {
            let stack = stack.borrow();
            stack
                .iter()
                .rev()
                .find(|entry| entry.cell_id == cell_id)
                .and_then(|entry| Arc::clone(&entry.value).downcast::<T>().ok())
        })
    }

    /// 将覆盖值压入当前线程局部覆盖栈并返回负责弹出恢复的 RAII 守卫。
    fn enter_scoped(&self, value: Arc<T>) -> ScopedTlsGuard<'_> {
        let cell_id = self.ensure_scope_id();
        let token = NEXT_SCOPE_TOKEN.fetch_add(1, Ordering::Relaxed);
        // 先完成当前线程 TLS 压栈，再递增活跃计数并立即构造 RAII 守卫，
        // 避免线程析构期访问 TLS 触发 panic 时造成 `scoped_active` 计数永久泄漏。
        SCOPED_OVERRIDES.with(|stack| {
            stack.borrow_mut().push(ScopedEntry {
                cell_id,
                token,
                value,
            });
        });
        self.scoped_active.fetch_add(1, Ordering::Release);
        ScopedTlsGuard {
            active_counter: &self.scoped_active,
            token,
        }
    }
}

/// 局部作用域覆盖的 RAII 恢复守卫；销毁时移除对应线程局部条目并递减活跃计数。
struct ScopedTlsGuard<'a> {
    /// 对应 [`GlobalCell`] 的活跃覆盖计数器。
    active_counter: &'a AtomicUsize,
    /// 本次压栈的唯一令牌，用于精准移除。
    token: u64,
}

impl Drop for ScopedTlsGuard<'_> {
    /// 即使在 panic unwind 路径下也可靠移除覆盖条目并归还活跃计数。
    fn drop(&mut self) {
        let _ = SCOPED_OVERRIDES.try_with(|stack| {
            let mut stack = stack.borrow_mut();
            if let Some(pos) = stack.iter().rposition(|entry| entry.token == self.token) {
                stack.remove(pos);
            }
        });
        self.active_counter.fetch_sub(1, Ordering::Release);
    }
}

/// 每次 `poll` 进出时自动切换线程局部覆盖栈的纯标准库异步包装器。
struct ScopedFuture<'a, T: Send + Sync + 'static, F> {
    /// 目标全局槽引用。
    cell: &'a GlobalCell<T>,
    /// 本异步任务独享的临时覆盖值。
    scoped: Arc<T>,
    /// 堆固定后的内部 Future，使外层结构无需 `unsafe` 即可满足 `Unpin` 轮询。
    future: Pin<Box<F>>,
}

impl<T: Send + Sync + 'static, F: Future> Future for ScopedFuture<'_, T, F> {
    type Output = F::Output;

    /// 进入轮询前压入当前线程覆盖，返回（含 `Pending` / `Ready` / unwind）时立即弹出。
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let _guard = self.cell.enter_scoped(Arc::clone(&self.scoped));
        self.future.as_mut().poll(cx)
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
            match std::mem::replace(&mut *gate, InitState::Idle) {
                InitState::Idle => Vec::new(),
                InitState::Initializing { waiters } => waiters,
            }
        };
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

/// 获取读写锁读守卫并在发生锁中毒时恢复内部状态。
fn read_unpoisoned<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// 获取读写锁写守卫并在发生锁中毒时恢复内部状态。
fn write_unpoisoned<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}
