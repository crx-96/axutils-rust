//! `axutils-sql`：强类型泛型与动态 SQLx 数据库客户端及受管事务子包。
//!
//! 废除旧版 `SqlxUtils` 空壳、裸 `OnceLock` 以及所有 `_async` 方法后缀：
//! - 提供泛型强类型 [`SqlClient<DB>`] 与受管事务 [`SqlTransaction<'c, DB>`]（自动继承
//!   `max_rows` 结果行数截断上限），并按启用的驱动 feature 导出 `PgClient`、
//!   `MySqlClient`、`SqliteClient` 与动态 `AnySqlClient` 别名；
//! - [`SqlError`] 实现 [`axutils_core::error::ErrorMeta`]，全链路脱敏（`source()` 恒为
//!   `None`），在 [`SqlError::Database`] 中安全保留 5 字节 ASCII [`SqlState`] 与唯一性
//!   标记，提供 [`SqlError::sql_state`]、[`SqlError::is_postgres_transaction_conflict`]
//!   与 [`SqlError::is_unique_violation`]；
//! - 默认禁用 SQLx 原生语句日志以守住脱敏基线，并可通过 [`SqlConfig::with_statement_log_level`]
//!   与 [`SqlConfig::with_slow_statement_logging`] 按需开启 `sqlx::query` 原生语句/慢查询日志；
//! - 启用 `global` feature 后通过 [`axutils_core::cell::GlobalCell`] 提供可卸载、可作用域
//!   覆盖的全局客户端入口。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

mod backend;
mod client;
mod config;
mod error;
#[cfg(feature = "global")]
mod global;
#[cfg(feature = "postgres")]
mod postgres;
mod telemetry;
mod transaction;
mod url_policy;

pub use client::SqlClient;
pub use config::{SqlConfig, SqlDriver, SqlStatementLogLevel};
pub use error::{SqlError, SqlState, SqlTransportErrorKind, is_unique_violation};
#[cfg(feature = "postgres")]
#[cfg_attr(docsrs, doc(cfg(feature = "postgres")))]
pub use postgres::is_postgres_transaction_conflict;
pub use transaction::SqlTransaction;

#[cfg(feature = "global")]
#[cfg_attr(docsrs, doc(cfg(feature = "global")))]
pub use axutils_core::cell::{GlobalCell, GlobalError};
#[cfg(all(feature = "global", feature = "any"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "global", feature = "any"))))]
pub use global::global_any;
#[cfg(all(feature = "global", feature = "mysql"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "global", feature = "mysql"))))]
pub use global::global_mysql;
#[cfg(all(feature = "global", feature = "postgres"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "global", feature = "postgres"))))]
pub use global::global_postgres;
#[cfg(all(feature = "global", feature = "sqlite"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "global", feature = "sqlite"))))]
pub use global::global_sqlite;

#[cfg(feature = "postgres")]
#[cfg_attr(docsrs, doc(cfg(feature = "postgres")))]
/// PostgreSQL 强类型客户端别名。
pub type PgClient = SqlClient<sqlx::Postgres>;
#[cfg(feature = "postgres")]
#[cfg_attr(docsrs, doc(cfg(feature = "postgres")))]
/// PostgreSQL 强类型受管事务别名。
pub type PgTransaction<'c> = SqlTransaction<'c, sqlx::Postgres>;

#[cfg(feature = "mysql")]
#[cfg_attr(docsrs, doc(cfg(feature = "mysql")))]
/// MySQL / MariaDB 强类型客户端别名。
pub type MySqlClient = SqlClient<sqlx::MySql>;
#[cfg(feature = "mysql")]
#[cfg_attr(docsrs, doc(cfg(feature = "mysql")))]
/// MySQL / MariaDB 强类型受管事务别名。
pub type MySqlTransaction<'c> = SqlTransaction<'c, sqlx::MySql>;

#[cfg(feature = "sqlite")]
#[cfg_attr(docsrs, doc(cfg(feature = "sqlite")))]
/// SQLite 强类型客户端别名。
pub type SqliteClient = SqlClient<sqlx::Sqlite>;
#[cfg(feature = "sqlite")]
#[cfg_attr(docsrs, doc(cfg(feature = "sqlite")))]
/// SQLite 强类型受管事务别名。
pub type SqliteTransaction<'c> = SqlTransaction<'c, sqlx::Sqlite>;

#[cfg(feature = "any")]
#[cfg_attr(docsrs, doc(cfg(feature = "any")))]
/// SQLx 动态 `Any` 驱动客户端别名。
pub type AnySqlClient = SqlClient<sqlx::Any>;
#[cfg(feature = "any")]
#[cfg_attr(docsrs, doc(cfg(feature = "any")))]
/// SQLx 动态 `Any` 驱动受管事务别名。
pub type AnySqlTransaction<'c> = SqlTransaction<'c, sqlx::Any>;
