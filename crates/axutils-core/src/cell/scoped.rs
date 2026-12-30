//! [`GlobalCell`] 线程局部作用域覆盖栈与同步/异步隔离包装器。

use std::{
    any::Any,
    cell::RefCell,
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};

use super::GlobalCell;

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

impl<T: Send + Sync + 'static> GlobalCell<T> {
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
    pub(super) fn lookup_scoped(&self) -> Option<Arc<T>> {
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
