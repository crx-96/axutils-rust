//! `axutils-core` 是 `axutils` 4.0 工作区的 L0 零外部依赖核心基础包。
//!
//! 本包默认不依赖任何第三方 crate，提供全工作区统一复用的基础设施原语：
//! - [`error`]：统一错误分类 [`error::ErrorCategory`] 与错误元数据特征 [`error::ErrorMeta`]；
//! - [`cell`]：纯标准库、零 Tokio 依赖的可卸载/可热替换/支持异步单飞与测试作用域覆盖的
//!   [`cell::GlobalCell`]；
//! - [`secret`]：恒脱敏包装 [`secret::Redacted`] 与敏感凭据容器 [`secret::Secret`]、
//!   [`secret::SecretString`]、[`secret::SecretBytes`]（支持可选 `zeroize` feature）；
//! - [`telemetry`]：惰性计时门控宏与脱敏观测事件辅助工具（未启用 `tracing` feature 时零开销）；
//! - [`tree`]：连续内存索引与显式栈的森林构建及后序转换；
//! - [`concurrency`]：16 分片无伪共享、拒绝零分配的进程内键控准入器 [`concurrency::KeyedAdmission`]；
//! - [`path`]：词法路径判断、获取与归一化拼接函数。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

pub mod cell;
pub mod concurrency;
pub mod error;
pub mod path;
pub mod secret;
pub mod telemetry;
pub mod tree;
