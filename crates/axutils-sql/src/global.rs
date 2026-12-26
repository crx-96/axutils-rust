//! 基于 [`GlobalCell`] 的可卸载、可作用域覆盖的全局数据库客户端入口。

use axutils_core::cell::GlobalCell;

#[cfg(feature = "postgres")]
/// 返回全局 PostgreSQL 客户端槽位。
pub fn global_postgres() -> &'static GlobalCell<crate::PgClient> {
    static CELL: GlobalCell<crate::PgClient> = GlobalCell::new();
    &CELL
}

#[cfg(feature = "mysql")]
/// 返回全局 MySQL / MariaDB 客户端槽位。
pub fn global_mysql() -> &'static GlobalCell<crate::MySqlClient> {
    static CELL: GlobalCell<crate::MySqlClient> = GlobalCell::new();
    &CELL
}

#[cfg(feature = "sqlite")]
/// 返回全局 SQLite 客户端槽位。
pub fn global_sqlite() -> &'static GlobalCell<crate::SqliteClient> {
    static CELL: GlobalCell<crate::SqliteClient> = GlobalCell::new();
    &CELL
}

#[cfg(feature = "any")]
/// 返回全局动态 `Any` 客户端槽位。
pub fn global_any() -> &'static GlobalCell<crate::AnySqlClient> {
    static CELL: GlobalCell<crate::AnySqlClient> = GlobalCell::new();
    &CELL
}
