//! `axutils` 4.0 L4 统一聚合门面 crate。
//!
//! 本包自身不包含任何业务逻辑实现，仅按四层单向 DAG 重导出工作区内全部 17 个领域子包，
//! 并通过 `?/tracing` 弱依赖语法实现正交 feature 路由。
//!
//! # 默认零外部第三方依赖契约
//!
//! 在 `--no-default-features`（即默认）模式下，本包仅引入 5 个零外部第三方依赖的工作区子包：
//! - [`core`]（并顶层直出 [`cell`]、[`concurrency`]、[`error`]、[`path`]、[`secret`]、
//!   [`telemetry`]、[`tree`]）
//! - [`codec`]（默认提供 `hex` 与 UTF-8 `TextEncoding`）
//! - [`text`]（默认提供 HTML 转义、占位符替换、脱敏掩码、时长格式化与零依赖邮箱/大陆手机校验）
//! - [`time`]（默认提供 `UnixTimestamp`、`TimeZoneOffset` 与预编译 `DateTimeTemplate`）
//! - [`fs`]（默认提供同步有界读写、目录操作、原子写与双缓冲流式 `transfer`）
//!
//! # 按需启用的领域子包
//!
//! 其余 12 个领域子包均按正交 feature 显式按需启用，绝不反向拉起无关依赖：
//! - `aes` / `md5` / `sha256` / `hmac` / `constant-time` / `secure-random` -> `crypto`
//! - `jwt` -> `jwt`
//! - `config`（及 `config-yaml` / `config-toml` / `config-ini` / `config-async`）-> `config`
//! - `log` -> `log`
//! - `rt`（及 `task-group`）-> `rt`
//! - `scheduler` -> `scheduler`
//! - `http-sync` / `http-async` / `http-json` -> `http`
//! - `redis-sync` / `redis-async`（及 `redis-cluster` / `redis-cluster-async` / `redis-invalidation`）-> `redis`
//! - `sql-postgres` / `sql-mysql` / `sql-sqlite` / `sql-any` / `sql` -> `sql`
//! - `email-sync` / `email-async` -> `email`
//! - `axum`（及 `axum-tower` / `axum-tower-http` / `axum-governor` / `axum-pagination`）-> `axum`
//! - `image`（及 `image-jpeg` / `image-png` / `image-webp` / `image-gif` / `image-bmp` / `image-tiff` / `image-ico` / `image-async`）-> `image`

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

// 默认零第三方依赖基础能力（L0–L2 基础子包）
pub use axutils_codec as codec;
pub use axutils_core as core;
pub use axutils_core::{cell, concurrency, error, path, secret, telemetry, tree};
pub use axutils_fs as fs;
pub use axutils_text as text;
pub use axutils_time as time;

/// 纯密码学与操作系统 CSPRNG 安全随机能力（由 `aes`、`md5`、`sha256`、`hmac`、`constant-time` 或 `secure-random` 启用）。
#[cfg(any(
    feature = "aes",
    feature = "md5",
    feature = "sha256",
    feature = "hmac",
    feature = "constant-time",
    feature = "secure-random"
))]
#[cfg_attr(
    docsrs,
    doc(cfg(any(
        feature = "aes",
        feature = "md5",
        feature = "sha256",
        feature = "hmac",
        feature = "constant-time",
        feature = "secure-random"
    )))
)]
pub use axutils_crypto as crypto;

/// 固定算法、先验签后单遍有界解码的 JWS 令牌能力（由 `jwt` 启用）。
#[cfg(feature = "jwt")]
#[cfg_attr(docsrs, doc(cfg(feature = "jwt")))]
pub use axutils_jwt as jwt;

/// JSON / `.env` 及可选 YAML / TOML / INI 有界配置加载器（由 `config` 启用）。
#[cfg(feature = "config")]
#[cfg_attr(docsrs, doc(cfg(feature = "config")))]
pub use axutils_config as config;

/// 非阻塞控制台与滚动文件结构化日志（由 `log` 启用）。
#[cfg(feature = "log")]
#[cfg_attr(docsrs, doc(cfg(feature = "log")))]
pub use axutils_log as log;

/// 最小 Tokio 运行时构建、跨平台关闭信号与协作式任务组（由 `rt` 启用）。
#[cfg(feature = "rt")]
#[cfg_attr(docsrs, doc(cfg(feature = "rt")))]
pub use axutils_rt as rt;

/// 基于 `jiff` IANA 时区与 `croner` 的有界定时调度器（由 `scheduler` 启用）。
#[cfg(feature = "scheduler")]
#[cfg_attr(docsrs, doc(cfg(feature = "scheduler")))]
pub use axutils_scheduler as scheduler;

/// 正交同步/异步受限 HTTP 客户端与链式请求构建器（由 `http-sync`、`http-async` 或 `http-json` 启用）。
#[cfg(any(feature = "http-sync", feature = "http-async", feature = "http-json"))]
#[cfg_attr(
    docsrs,
    doc(cfg(any(feature = "http-sync", feature = "http-async", feature = "http-json")))
)]
pub use axutils_http as http;

/// 正交同步/异步 Redis 单机、集群、租约锁与失效队列客户端（由 `redis-sync` 或 `redis-async` 启用）。
#[cfg(any(feature = "redis-sync", feature = "redis-async"))]
#[cfg_attr(docsrs, doc(cfg(any(feature = "redis-sync", feature = "redis-async"))))]
pub use axutils_redis as redis;

/// 泛型强类型与动态 SQLx 数据库客户端及受管事务（由 `sql-*` 或 `sql` 启用）。
#[cfg(any(
    feature = "sql-postgres",
    feature = "sql-mysql",
    feature = "sql-sqlite",
    feature = "sql-any"
))]
#[cfg_attr(
    docsrs,
    doc(cfg(any(
        feature = "sql-postgres",
        feature = "sql-mysql",
        feature = "sql-sqlite",
        feature = "sql-any"
    )))
)]
pub use axutils_sql as sql;

/// 正交同步/异步 SMTP 邮件客户端（由 `email-sync` 或 `email-async` 启用）。
#[cfg(any(feature = "email-sync", feature = "email-async"))]
#[cfg_attr(docsrs, doc(cfg(any(feature = "email-sync", feature = "email-async"))))]
pub use axutils_email as email;

/// Axum HTTP/1 服务组装、中间件限额、请求头解析与优雅停机（由 `axum` 启用）。
#[cfg(feature = "axum")]
#[cfg_attr(docsrs, doc(cfg(feature = "axum")))]
pub use axutils_axum as axum;

/// 有界防炸弹多格式图片严格内容校验与异步并发校验池（由 `image` 或 `image-*` 启用）。
#[cfg(feature = "image")]
#[cfg_attr(docsrs, doc(cfg(feature = "image")))]
pub use axutils_image as image;
