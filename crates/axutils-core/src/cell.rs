//! 纯标准库、零 Tokio 依赖的可替换与可作用域覆盖全局槽 [`GlobalCell`]。
//!
//! 相比不可逆的 [`std::sync::OnceLock`]，[`GlobalCell`] 支持：
//! - 显式初始化 [`GlobalCell::init`]、热替换 [`GlobalCell::replace`] 与卸载清零 [`GlobalCell::take`]；
//! - 基于 `std::sync::Mutex<InitState> + Vec<Waker>` 的纯标准库异步单飞惰性初始化
//!   [`GlobalCell::get_or_try_init_async`]；
//! - 基于 `thread_local!` 覆盖栈的同步 [`GlobalCell::with_scoped`] 与异步
//!   [`GlobalCell::with_scoped_async`] 隔离作用域，让测试和局部上下文无需竞争进程级单例。

mod scoped;
mod singleflight;

use std::{
    error::Error,
    fmt,
    sync::{
        Arc, Condvar, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use crate::error::{ErrorCategory, ErrorMeta};
use singleflight::InitState;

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
    /// 单飞初始化门闩，仅协调并发初始化竞争，不跨越 `.await` 或初始化回调持锁。
    init_gate: Mutex<InitState>,
    /// 同步单飞初始化等待条件变量，与 `init_gate` 配合实现零 Tokio 线程阻塞唤醒。
    init_condvar: Condvar,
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
            init_condvar: Condvar::new(),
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
}

/// 获取读写锁读守卫并在发生锁中毒时恢复内部状态。
pub(super) fn read_unpoisoned<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// 获取读写锁写守卫并在发生锁中毒时恢复内部状态。
pub(super) fn write_unpoisoned<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}
