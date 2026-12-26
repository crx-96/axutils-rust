//! `axutils-email` 是 `axutils` 4.0 工作区的 L3 邮件发送子包。
//!
//! 本包提供彼此正交、零 `_async` 后缀的双栈 SMTP 客户端：
//! - 启用 `sync` feature 后导出同步 [`EmailClient`]（基于 `lettre/pool`）；
//! - 启用 `async` feature 后导出异步 [`AsyncEmailClient`]（内置 `tokio::sync::Semaphore`
//!   有界并发连接池与空闲回收）；
//! - 启用 `global` feature 后导出基于 [`axutils_core::cell::GlobalCell`] 的 [`global`] 模块；
//! - 启用 `tracing` feature 后通过惰性计时宏发射全链路脱敏观测事件。
//!
//! 凭据使用 [`axutils_core::secret::Zeroizing`] 保护并避免构造期多余明文克隆，
//! [`EmailError`] 实现 [`axutils_core::error::ErrorMeta`] 且 `Display`/`Debug`/`source()`
//! 全链路脱敏。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

mod address;
#[cfg(feature = "async")]
mod async_client;
mod config;
mod error;
#[cfg(feature = "global")]
#[cfg_attr(docsrs, doc(cfg(feature = "global")))]
pub mod global;
mod message;
#[cfg(feature = "sync")]
mod sync_client;

#[cfg(feature = "async")]
#[cfg_attr(docsrs, doc(cfg(feature = "async")))]
pub use async_client::AsyncEmailClient;
pub use config::{EmailConfig, EmailConfigBuilder, EmailSecurity};
pub use error::{EmailError, EmailTransportErrorKind};
#[cfg(any(feature = "sync", feature = "async"))]
use lettre::transport::smtp::response::{Response, Severity};
pub use message::{EmailAttachment, EmailBody, EmailMessage, EmailMessageBuilder};
#[cfg(feature = "sync")]
#[cfg_attr(docsrs, doc(cfg(feature = "sync")))]
pub use sync_client::EmailClient;

/// 验证响应是否为 SMTP 正向完成码（2xx），供同步与异步客户端共用。
#[cfg(any(feature = "sync", feature = "async"))]
pub(crate) fn require_completion(response: &Response) -> Result<(), EmailError> {
    if response.code().severity == Severity::PositiveCompletion {
        Ok(())
    } else {
        Err(EmailError::Transport(EmailTransportErrorKind::SmtpResponse))
    }
}
