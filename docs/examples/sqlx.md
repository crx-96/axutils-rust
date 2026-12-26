# 数据库客户端与受管事务 (`axutils::sql`)

4.0 废除了 `SqlxUtils` 空壳与所有 `_async` 后缀，提供编译期强类型泛型 `SqlClient<DB>`
（类型别名 `PgClient`、`MySqlClient`、`SqliteClient`）以及动态 `AnySqlClient`；受管事务
`SqlTransaction<'c, DB>` 自动继承 `max_rows` 行数截断上限，`SqlError` 全链路脱敏并保留
5 字节 ASCII `SqlState`。

## SQLite 内存库连接、查询与事务

<!-- axutils-example: features=[sql-sqlite] deps=[tokio:rt, tokio:time] -->
```rust
use axutils::sql::{SqlConfig, SqlError, SqliteClient};
use tokio::runtime::Builder;

fn main() -> Result<(), SqlError> {
    let config = SqlConfig::new("sqlite::memory:")?.with_max_rows(128)?;
    let runtime = Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("build tokio runtime");

    runtime.block_on(async {
        let client = SqliteClient::connect(config).await?;
        let tx = client.begin().await?;
        tx.rollback().await?;
        Ok(())
    })
}
```

## 按需开启 SQLx 原生语句与慢查询日志

默认禁用 SQLx 原生语句日志以避免泄露内联字面量；排障时可通过 `SqlStatementLogLevel`
按需开启，并配合 `axutils::log` 的 `directives`（如 `sqlx::query=debug`）输出原生 SQL：

<!-- axutils-example: features=[sql-sqlite, log] deps=[tokio:rt, tokio:time] -->
```rust
use std::time::Duration;

use axutils::{
    log::{LogConfig, LogLevel, init_global},
    sql::{SqlConfig, SqlError, SqlStatementLogLevel, SqliteClient},
};
use tokio::runtime::Builder;

fn main() -> Result<(), SqlError> {
    let log_cfg = LogConfig::new()
        .with_level(LogLevel::Info)
        .with_directives("sqlx::query=debug");
    let _guard = init_global(log_cfg).expect("init global log");

    let config = SqlConfig::new("sqlite::memory:")?
        .with_statement_log_level(SqlStatementLogLevel::Debug)
        .with_slow_statement_logging(SqlStatementLogLevel::Warn, Duration::from_millis(200))?;
    let runtime = Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("build tokio runtime");

    runtime.block_on(async {
        let client = SqliteClient::connect(config).await?;
        let one: i64 = client.fetch_scalar(client.query_scalar("SELECT 1")).await?;
        assert_eq!(one, 1);
        client.close().await?;
        Ok(())
    })
}
```
