//! `axutils-http`：正交解耦的同步/异步受限 HTTP 客户端子包。
//!
//! 本包默认零外部第三方依赖（仅依赖 `axutils-core`），按正交 feature 独立启用传输栈：
//! - `sync`：基于 `ureq` 的同步阻塞客户端 [`HttpClient`]（零 `reqwest`/`tokio` 依赖）；
//! - `async`：基于 `reqwest` + `tokio` 的异步客户端 [`AsyncHttpClient`]（零 `ureq` 依赖）；
//! - `json`：基于 `serde` / `serde_json` / `serde_urlencoded` 的链式 `.query()` / `.json()` /
//!   `.form()` 与 `resp.json::<T>()` 编解码；
//! - `global`：基于 [`axutils_core::cell::GlobalCell`] 的可替换、可作用域隔离全局客户端槽
//!   [`global_sync`] 与 [`global_async`]；
//! - `tracing`：基于 `axutils_core::telemetry::maybe_start_timer!` 的脱敏观测事件。
//!
//! # 核心安全与性能契约
//!
//! - 默认关闭系统代理、自动重定向与隐式重试，强制校验 URL、Header 与请求/响应体预算；
//! - 跨源请求及可选受控跨源重定向自动剥离 `Authorization`、`Proxy-Authorization`、`Cookie`
//!   与 `Set-Cookie` 等敏感头；
//! - 支持显式自定义根 CA 证书（PEM），始终强制证书链与主机名校验，不提供跳过校验开关；
//! - 请求体与响应体统一使用 `bytes::Bytes` 实现重试、单飞广播与完成缓存 O(1) 零拷贝；
//! - 16 分片锁单飞合并 + 实例级 `RandomState` 哈希，并支持 Leader 取消后 Follower 优雅接棒；
//! - `RetryPolicy` 基于 64 字节位图实现 `Copy`，内置指数退避 Jitter 并正名 `max_attempts` /
//!   `max_retries`。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

mod deduplication;
mod error;
mod headers;
mod method;
mod options;
mod retry;
mod telemetry;

#[cfg(any(feature = "sync", feature = "async"))]
mod coalesce;
#[cfg(any(feature = "sync", feature = "async"))]
mod config;
#[cfg(any(feature = "sync", feature = "async"))]
mod planner;
#[cfg(any(feature = "sync", feature = "async"))]
mod prepared;
#[cfg(any(feature = "sync", feature = "async"))]
mod request;
#[cfg(any(feature = "sync", feature = "async"))]
mod response;

#[cfg(feature = "sync")]
mod sync_client;

#[cfg(feature = "async")]
mod async_client;

pub use deduplication::{DeduplicationMode, DeduplicationPolicy};
pub use error::{HttpError, HttpTransportErrorKind};
pub use headers::HttpHeaders;
pub use method::{HttpMethod, MethodToken};
pub use options::HttpRequestOptions;
pub use retry::{RetryPolicy, StatusBitmap};

#[cfg(any(feature = "sync", feature = "async"))]
#[cfg_attr(docsrs, doc(cfg(any(feature = "sync", feature = "async"))))]
pub use config::{HttpConfig, HttpConfigBuilder};
#[cfg(any(feature = "sync", feature = "async"))]
#[cfg_attr(docsrs, doc(cfg(any(feature = "sync", feature = "async"))))]
pub use request::{HttpRequest, HttpRequestBuilder};
#[cfg(any(feature = "sync", feature = "async"))]
#[cfg_attr(docsrs, doc(cfg(any(feature = "sync", feature = "async"))))]
pub use response::HttpResponse;

#[cfg(feature = "sync")]
#[cfg_attr(docsrs, doc(cfg(feature = "sync")))]
pub use sync_client::{HttpClient, SyncRequestBuilder};

#[cfg(feature = "async")]
#[cfg_attr(docsrs, doc(cfg(feature = "async")))]
pub use async_client::{AsyncHttpClient, AsyncRequestBuilder};

#[cfg(feature = "global")]
#[cfg_attr(docsrs, doc(cfg(feature = "global")))]
pub use axutils_core::cell::{GlobalCell, GlobalError};

/// 返回进程级共享的同步 HTTP 客户端全局槽位。
///
/// 基于 [`GlobalCell`] 支持初始化、热替换、卸载清零与线程局部作用域覆盖（[`GlobalCell::with_scoped`]）。
#[cfg(all(feature = "global", feature = "sync"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "global", feature = "sync"))))]
pub fn global_sync() -> &'static GlobalCell<HttpClient> {
    /// 进程级同步 HTTP 客户端全局槽。
    static GLOBAL_SYNC_HTTP: GlobalCell<HttpClient> = GlobalCell::new();
    &GLOBAL_SYNC_HTTP
}

/// 返回进程级共享的异步 HTTP 客户端全局槽位。
///
/// 基于 [`GlobalCell`] 支持初始化、异步单飞惰性初始化、热替换、卸载清零与异步局部作用域覆盖
/// （[`GlobalCell::with_scoped_async`]）。
#[cfg(all(feature = "global", feature = "async"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "global", feature = "async"))))]
pub fn global_async() -> &'static GlobalCell<AsyncHttpClient> {
    /// 进程级异步 HTTP 客户端全局槽。
    static GLOBAL_ASYNC_HTTP: GlobalCell<AsyncHttpClient> = GlobalCell::new();
    &GLOBAL_ASYNC_HTTP
}
