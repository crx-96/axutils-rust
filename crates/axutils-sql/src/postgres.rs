//! PostgreSQL 原生错误的只读事务冲突分类辅助函数。

use sqlx::Error as BackendError;

use crate::error::SqlState;

/// 判断原生 SQLx 错误是否报告 PostgreSQL 事务冲突（`40001` 或 `40P01`）。
///
/// 仅读取结构化 `SQLSTATE`，不解析或格式化数据库错误消息、SQL 或连接信息。
pub fn is_postgres_transaction_conflict(error: &BackendError) -> bool {
    error
        .as_database_error()
        .and_then(|db_err| db_err.code())
        .as_deref()
        .and_then(SqlState::from_code)
        .is_some_and(SqlState::is_postgres_transaction_conflict)
}
