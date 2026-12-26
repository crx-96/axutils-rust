//! 基于 [`GlobalCell`] 的可卸载、可热替换与可作用域覆盖的全局邮件客户端入口。

#[cfg(any(feature = "sync", feature = "async"))]
use axutils_core::cell::GlobalCell;

#[cfg(feature = "async")]
use crate::AsyncEmailClient;
#[cfg(feature = "sync")]
use crate::EmailClient;

#[cfg(feature = "sync")]
static SYNC_EMAIL: GlobalCell<EmailClient> = GlobalCell::new();

#[cfg(feature = "async")]
static ASYNC_EMAIL: GlobalCell<AsyncEmailClient> = GlobalCell::new();

/// 返回同步 [`EmailClient`] 的进程级 [`GlobalCell`] 单例容器。
#[cfg(feature = "sync")]
#[cfg_attr(docsrs, doc(cfg(all(feature = "global", feature = "sync"))))]
pub fn global_sync() -> &'static GlobalCell<EmailClient> {
    &SYNC_EMAIL
}

/// 返回异步 [`AsyncEmailClient`] 的进程级 [`GlobalCell`] 单例容器。
#[cfg(feature = "async")]
#[cfg_attr(docsrs, doc(cfg(all(feature = "global", feature = "async"))))]
pub fn global_async() -> &'static GlobalCell<AsyncEmailClient> {
    &ASYNC_EMAIL
}
