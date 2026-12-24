//! 便利工具 façade 的统一公共入口。
//!
//! 本模块内的无状态实现子模块保持私有，其余领域工具直接从对应领域内部入口重导出；
//! 调用方应从本模块导入 `XxxUtils`。领域 Client、配置、错误和
//! 数据模型则从对应的 `axutils::<domain>` 模块导入。

mod format_utils;
mod path_utils;

#[cfg(feature = "rand")]
mod random_utils;
#[cfg(feature = "regex")]
mod reg_utils;

pub use crate::convert::facade::ConvertUtils;
pub use crate::crypto::facade::CryptoUtils;
pub use crate::fs::facade::FsUtils;
pub use crate::time::facade::TimeUtils;
pub use format_utils::FormatUtils;
pub use path_utils::PathUtils;

#[cfg(any(feature = "template-strfmt", feature = "template-minijinja"))]
pub use format_utils::TemplateEngine;
#[cfg(feature = "rand")]
pub use random_utils::{LetterCase, RandomRangeError, RandomUtils};
#[cfg(feature = "regex")]
pub use reg_utils::RegUtils;

#[cfg(feature = "axum")]
pub use crate::axum::global::AxumUtils;
#[cfg(feature = "config")]
pub use crate::config::facade::ConfigUtils;
#[cfg(feature = "email")]
pub use crate::email::global::EmailUtils;
#[cfg(feature = "http")]
pub use crate::http::global::HttpUtils;
#[cfg(feature = "jwt")]
pub use crate::jwt::global::JwtUtils;
#[cfg(feature = "logging")]
pub use crate::logging::facade::LogUtils;
#[cfg(feature = "redis")]
pub use crate::redis::global::RedisUtils;
#[cfg(feature = "scheduler")]
pub use crate::scheduler::global::SchedulerUtils;
#[cfg(any(
    feature = "sqlx",
    feature = "sqlx-postgres",
    feature = "sqlx-mysql",
    feature = "sqlx-sqlite",
))]
pub use crate::sqlx::global::SqlxUtils;
#[cfg(feature = "tokio")]
pub use crate::tokio::facade::TokioUtils;
