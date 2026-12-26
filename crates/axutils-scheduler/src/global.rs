//! 基于 [`axutils_core::cell::GlobalCell`] 的可卸载/可替换全局调度器槽。

use axutils_core::cell::GlobalCell;

use crate::Scheduler;

/// 进程级全局调度器单元格；支持 `init`、`get`、`replace`、`take` 与 `with_scoped` 测试隔离。
static GLOBAL_SCHEDULER: GlobalCell<Scheduler> = GlobalCell::new();

/// 返回进程级全局 [`Scheduler`] 单元格引用。
#[must_use]
pub fn global() -> &'static GlobalCell<Scheduler> {
    &GLOBAL_SCHEDULER
}
