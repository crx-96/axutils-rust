//! 跨平台操作系统关闭信号等待工具。

#[cfg(unix)]
use std::{
    future::{Future, poll_fn},
    pin::pin,
    task::Poll,
};

use tokio::signal;

use crate::{RtError, try_current_handle};

/// 跨平台操作系统关闭信号原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ShutdownReason {
    /// 所有平台通用的 Ctrl+C 中断信号。
    CtrlC,
    /// Unix 平台的 `SIGTERM` 终止信号。
    #[cfg(unix)]
    SigTerm,
}

/// 等待操作系统关闭信号（所有平台监听 Ctrl+C，Unix 额外监听 `SIGTERM`）。
///
/// 无论在 Unix 还是 Windows/非 Unix 平台，首次轮询前都会统一校验当前线程是否存在 Tokio
/// runtime 上下文；缺少 runtime 时稳定返回 [`RtError::RuntimeRequired`]。信号注册或等待
/// 失败时返回仅携带 `io::ErrorKind` 的 [`RtError::Signal`]。
///
/// # Panics
///
/// 若在未启用 I/O driver 的自定义 Tokio runtime 上轮询，Tokio 注册信号时会 panic。
pub async fn wait_for_shutdown() -> Result<ShutdownReason, RtError> {
    // 跨平台统一前置校验 runtime，消除 Windows 与 Unix 上无 runtime 行为不一致的缺陷。
    try_current_handle()?;

    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())
            .map_err(|error| RtError::Signal { kind: error.kind() })?;
        let ctrl_c = signal::ctrl_c();
        let mut ctrl_c = pin!(ctrl_c);
        poll_fn(|cx| {
            if let Poll::Ready(result) = ctrl_c.as_mut().poll(cx) {
                return Poll::Ready(
                    result
                        .map(|()| ShutdownReason::CtrlC)
                        .map_err(|error| RtError::Signal { kind: error.kind() }),
                );
            }
            if let Poll::Ready(Some(())) = term.poll_recv(cx) {
                return Poll::Ready(Ok(ShutdownReason::SigTerm));
            }
            Poll::Pending
        })
        .await
    }
    #[cfg(not(unix))]
    {
        signal::ctrl_c()
            .await
            .map_err(|error| RtError::Signal { kind: error.kind() })?;
        Ok(ShutdownReason::CtrlC)
    }
}
