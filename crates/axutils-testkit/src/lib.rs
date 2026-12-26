//! `axutils-testkit`：工作区内部离线协议替身测试工具包。
//!
//! 全部协议替身仅绑定本地回环临时端口（`127.0.0.1:0`），内部由独立工作线程驱动并在
//! [`Drop`] 时主动唤醒关闭，不依赖真实外部服务或调用方 Tokio 运行时，可直接用于同步与
//! 异步集成测试：
//! - [`redis`]：单机 RESP2 与多端口 Redis Cluster 替身（含 `CLUSTER SLOTS`、`CLUSTER NODES`、
//!   `MOVED`、`ASK`/`ASKING`、慢握手延迟与连接统计）；
//! - [`smtp`]：明文 / STARTTLS / 隐式 TLS SMTP 替身（含认证校验、收件记录与并发峰值统计）；
//! - [`http`]：高并发回环 HTTP/HTTPS、门控并发与序列响应替身（含请求记录与重试计数）；
//! - [`sql`]：PostgreSQL `ErrorResponse` 与 MySQL `ERR_Packet` 离线 wire 协议桩；
//! - [`tls`]：共享的本地回环自签 TLS fixture 证书与 `rustls::ServerConfig`。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

pub mod http;
pub mod redis;
pub mod smtp;
pub mod sql;
pub mod tls;
