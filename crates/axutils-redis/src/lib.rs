//! `axutils-redis`：正交同步与异步的有界 Redis 单机、集群、租约锁与失效队列子包。
//!
//! # 正交 Feature 矩阵
//!
//! 本包默认不启用任何客户端栈（`default = []`），按需开启以下正交能力：
//! - `sync`：基于自研零后台线程有界同步连接池（锁外建连 + checkout 惰性淘汰，彻底移除 `r2d2`）的 `RedisClient` 与 `RedisLockGuard`；
//! - `async`：基于锁外单飞握手与有界并发事务池的 `AsyncRedisClient` 与 `RedisAsyncLockGuard`；
//! - `cluster`：启用 `RedisConfig::cluster` 与同步 Cluster 拓扑支持；
//! - `cluster-async`：启用 `cluster` + `async` 及锁外单飞握手的异步 Cluster 支持；
//! - `invalidation`：启用 `async` + `axutils-rt` 的单锁 `HashMap + BinaryHeap`（`O(log N)`）有界缓存失效队列；
//! - `global`：基于 [`axutils_core::cell::GlobalCell`] 提供可替换、可卸载、支持测试作用域隔离的全局客户端槽；
//! - `tracing`：通过 [`axutils_core::telemetry::maybe_start_timer!`] 发射脱敏命令、建连与失效队列观测事件。
//!
//! # 安全与脱敏边界
//!
//! - [`RedisConfig`] 密码字段使用 `Zeroizing<String>` 并实现 `ZeroizeOnDrop`，配置析构后自动清零；
//! - [`RedisError`] 实现 [`axutils_core::error::ErrorMeta`]，其 `Display`、`Debug` 与 `source()`
//!   绝不泄露连接 URL、凭据、业务 key/field/value 或底层第三方错误原文；
//! - 单键租约锁采用 `getrandom` 生成 32 字节 CSPRNG token 与单键 Lua `EVAL` 校验释放/续租。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

#[cfg(feature = "async")]
mod async_client;
mod codec;
#[cfg(any(feature = "sync", feature = "async"))]
mod commands;
mod config;
mod error;
#[cfg(feature = "invalidation")]
mod invalidation;
#[cfg(any(feature = "sync", feature = "async"))]
mod lock;
#[cfg(feature = "sync")]
mod pool;
mod script;
#[cfg(feature = "sync")]
mod sync_client;
#[cfg(any(feature = "sync", feature = "async"))]
mod telemetry;
mod transaction;

#[cfg(feature = "async")]
#[cfg_attr(docsrs, doc(cfg(feature = "async")))]
pub use async_client::AsyncRedisClient;
pub use config::RedisConfig;
pub use error::{RedisError, RedisTransportErrorKind};
#[cfg(feature = "invalidation")]
#[cfg_attr(docsrs, doc(cfg(feature = "invalidation")))]
pub use invalidation::{
    RedisInvalidationConfig, RedisInvalidationEnqueue, RedisInvalidationEvent,
    RedisInvalidationQueue,
};
#[cfg(feature = "async")]
#[cfg_attr(docsrs, doc(cfg(feature = "async")))]
pub use lock::RedisAsyncLockGuard;
#[cfg(feature = "sync")]
#[cfg_attr(docsrs, doc(cfg(feature = "sync")))]
pub use lock::RedisLockGuard;
pub use script::RedisScriptReply;
#[cfg(feature = "sync")]
#[cfg_attr(docsrs, doc(cfg(feature = "sync")))]
pub use sync_client::RedisClient;
pub use transaction::RedisTransaction;

#[cfg(feature = "global")]
#[cfg_attr(docsrs, doc(cfg(feature = "global")))]
pub use axutils_core::cell::{GlobalCell, GlobalError};

/// 返回进程级共享的全局同步 Redis 客户端槽位。
///
/// 底层基于 [`GlobalCell`] 实现，支持一次性初始化（[`GlobalCell::init`]）、热替换
/// （[`GlobalCell::replace`]）、卸载清零（[`GlobalCell::take`]）与线程局部测试作用域覆盖
/// （[`GlobalCell::with_scoped`]）。
#[cfg(all(feature = "global", feature = "sync"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "global", feature = "sync"))))]
pub fn global() -> &'static GlobalCell<RedisClient> {
    /// 进程级全局同步 Redis 客户端槽实例。
    static GLOBAL_SYNC_CLIENT: GlobalCell<RedisClient> = GlobalCell::new();
    &GLOBAL_SYNC_CLIENT
}

/// 返回进程级共享的全局异步 Redis 客户端槽位。
///
/// 支持异步单飞惰性初始化（[`GlobalCell::get_or_try_init_async`]）、热替换、卸载清零与
/// 异步任务安全作用域覆盖（[`GlobalCell::with_scoped_async`]）。
#[cfg(all(feature = "global", feature = "async"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "global", feature = "async"))))]
pub fn global_async() -> &'static GlobalCell<AsyncRedisClient> {
    /// 进程级全局异步 Redis 客户端槽实例。
    static GLOBAL_ASYNC_CLIENT: GlobalCell<AsyncRedisClient> = GlobalCell::new();
    &GLOBAL_ASYNC_CLIENT
}
