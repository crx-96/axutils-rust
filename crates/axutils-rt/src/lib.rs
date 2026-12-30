//! `axutils-rt` 是 `axutils` 4.0 工作区的 L2 运行时辅助子包。
//!
//! 本包仅依赖最小 `tokio` 特性（`rt`、`rt-multi-thread`、`sync`、`time`），按需开启：
//! - `signal`：跨平台关闭信号等待 `wait_for_shutdown` 与 `ShutdownReason`；
//! - `task-group`：基于 `tokio-util` 的协作式任务组 `TaskGroup`（关闭超时使用纯
//!   `tokio::time::timeout`，不依赖 `futures-timer`）。
//!
//! 与旧版 3.x 不同，本包不再提供空壳 `TokioUtils`，而是直接导出简洁的顶层运行时函数；
//! [`RtError`] 统一实现 [`axutils_core::error::ErrorMeta`]，且 `Display`、`Debug` 与
//! `source()` 全链路脱敏。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

use std::{
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    time::Duration,
};

use tokio::{
    runtime::{Handle, Runtime},
    sync::{broadcast, mpsc},
    task::JoinHandle,
    time::timeout as await_timeout,
};

mod config;
mod error;
#[cfg(feature = "signal")]
mod shutdown;
#[cfg(feature = "task-group")]
mod task_group;
mod task_guard;

pub use config::{RtConfig, RuntimeFlavor};
pub use error::RtError;
#[cfg(feature = "signal")]
#[cfg_attr(docsrs, doc(cfg(feature = "signal")))]
pub use shutdown::{ShutdownReason, wait_for_shutdown};
#[cfg(feature = "task-group")]
#[cfg_attr(docsrs, doc(cfg(feature = "task-group")))]
pub use task_group::TaskGroup;
pub use task_guard::TaskGuard;

/// `bounded_mpsc` 允许的最大通道容量上限，防止调用方误传无界容量耗尽内存。
const MAX_CHANNEL_CAPACITY: usize = 1_000_000;

/// 返回当前线程绑定的 Tokio runtime [`Handle`]。
///
/// 若当前线程未处于任何 runtime 或 `EnterGuard` 上下文中，返回 [`RtError::RuntimeRequired`]。
pub fn try_current_handle() -> Result<Handle, RtError> {
    Handle::try_current().map_err(|_| RtError::RuntimeRequired)
}

/// 判断当前线程是否位于 Tokio runtime 上下文中。
///
/// 返回 `true` 仅表示调用瞬间的线程上下文有效，不保证 runtime 所有者会长期存活。
pub fn has_runtime() -> bool {
    Handle::try_current().is_ok()
}

/// 在当前 Tokio runtime 上登记 `Send` future；缺少上下文时返回 [`RtError::RuntimeRequired`]。
pub fn spawn<F>(future: F) -> Result<JoinHandle<F::Output>, RtError>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    Ok(try_current_handle()?.spawn(future))
}

/// 在显式传入的 [`Handle`] 上登记 `Send` future，返回原生 [`JoinHandle`]。
pub fn spawn_on<F>(handle: &Handle, future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    handle.spawn(future)
}

/// 在当前 Tokio runtime 上登记 `Send` future，并立即由 [`TaskGuard`] 接管取消所有权。
///
/// 若当前线程不在 runtime 上下文中，返回 [`RtError::RuntimeRequired`]。
pub fn spawn_with_guard<F>(future: F) -> Result<TaskGuard<F::Output>, RtError>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    Ok(TaskGuard::new(spawn(future)?))
}

/// 在当前 runtime 的 blocking 线程池上执行闭包。
///
/// 闭包一旦开始运行，便无法通过丢弃句柄或超时强制终止。缺少 runtime 时返回
/// [`RtError::RuntimeRequired`]。
pub fn spawn_blocking<F, T>(f: F) -> Result<JoinHandle<T>, RtError>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    Ok(try_current_handle()?.spawn_blocking(f))
}

/// 为异步等待附加超时上限；超时后丢弃 `future` 并返回 [`RtError::Timeout`]。
///
/// # Panics
///
/// 与 [`tokio::time::timeout`] 一致：在没有 Tokio runtime 或未启用 time driver 的 runtime
/// 中创建并轮询返回值会 panic。
pub async fn with_timeout<F>(duration: Duration, future: F) -> Result<F::Output, RtError>
where
    F: Future,
{
    await_timeout(duration, future)
        .await
        .map_err(|_| RtError::Timeout)
}

/// 等待原生 [`JoinHandle`] 并将取消/panic 统一脱敏收敛为 [`RtError::Join`]。
pub async fn join<T>(handle: JoinHandle<T>) -> Result<T, RtError> {
    handle
        .await
        .map_err(|error| RtError::from_join_error(&error))
}

/// 创建容量在 `1..=1_000_000` 范围内的有界 Tokio `mpsc` 通道。
///
/// 容量越界时返回 `RtError::InvalidConfig { field: "channel_capacity" }`。
pub fn bounded_mpsc<T>(capacity: usize) -> Result<(mpsc::Sender<T>, mpsc::Receiver<T>), RtError> {
    if !(1..=MAX_CHANNEL_CAPACITY).contains(&capacity) {
        return Err(RtError::InvalidConfig {
            field: "channel_capacity",
        });
    }
    Ok(mpsc::channel(capacity))
}

/// 创建容量在 `1..=1_000_000` 范围内的有界 Tokio `broadcast` 发送端。
///
/// 避免直接调用 `tokio::sync::broadcast::channel(0)` 或超大容量时触发 panic；越界统一返回
/// `RtError::InvalidConfig { field: "channel_capacity" }`。调用方可通过 `sender.subscribe()`
/// 按需创建多个订阅接收端。
pub fn bounded_broadcast<T: Clone>(capacity: usize) -> Result<broadcast::Sender<T>, RtError> {
    if !(1..=MAX_CHANNEL_CAPACITY).contains(&capacity) {
        return Err(RtError::InvalidConfig {
            field: "channel_capacity",
        });
    }
    Ok(broadcast::channel(capacity).0)
}

/// 在当前线程未处于 runtime 上下文时构建拥有型 [`Runtime`]。
///
/// 检测到嵌套 runtime 上下文时返回 [`RtError::NestedRuntime`]。
pub fn build_runtime(config: &RtConfig) -> Result<Runtime, RtError> {
    if has_runtime() {
        return Err(RtError::NestedRuntime);
    }
    config
        .builder()?
        .build()
        .map_err(|error| RtError::RuntimeBuild { kind: error.kind() })
}

/// 按给定配置构建 runtime 并阻塞运行 `future`。
///
/// 正常返回或发生 panic unwind 时，都会先按 `config.shutdown_timeout()` 执行有限时长关闭，
/// 再在 panic 路径上恢复原 unwind 载荷。
pub fn run<F>(config: &RtConfig, future: F) -> Result<F::Output, RtError>
where
    F: Future,
{
    let runtime = build_runtime(config)?;
    let result = catch_unwind(AssertUnwindSafe(|| runtime.block_on(future)));
    runtime.shutdown_timeout(config.shutdown_timeout());
    match result {
        Ok(value) => Ok(value),
        Err(payload) => resume_unwind(payload),
    }
}
