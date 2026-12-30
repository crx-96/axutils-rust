//! `axutils-log` 是 `axutils` 4.0 工作区的 L2 结构化日志子包。
//!
//! 本包基于 `tracing`、`tracing-subscriber` 与 `tracing-appender` 提供：
//! - 控制台与滚动文件的非阻塞异步写盘（通过 [`LogGuard`] 保证退出前刷盘）；
//! - 局部作用域 [`tracing::Dispatch`] 构建入口 [`LogConfig::build_dispatch`] 与
//!   [`LogConfig::build_dispatch_with_writer`]，便于单进程多线程并行测试完全隔离；
//! - 进程级全局初始化入口 [`init_global`]（及 [`LogConfig::init_global`]）；
//! - 实现 [`axutils_core::error::ErrorMeta`] 且全链路脱敏的错误类型 [`LogError`]。
//!
//! 与旧版 3.x 不同，本包不再维护空壳 `LogUtils` 与不可逆裸 `OnceLock` 状态，也不包含
//! `NotInitialized` / `AlreadyInitialized` 错误变体。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

mod config;
mod dispatch;
mod error;
mod guard;

pub use config::{LogConfig, LogFileConfig, LogLevel, LogRotation, LogStream};
pub use dispatch::{build_dispatch, init_global};
pub use error::LogError;
pub use guard::LogGuard;
