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
