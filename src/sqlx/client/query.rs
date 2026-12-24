//! 查询构造、执行与有界结果收集；连接池生命周期由父模块维护。

use std::future::Future;

use futures_util::{Stream, StreamExt};
use sqlx::{
    Any, Error as UpstreamSqlxError, FromRow, SqlSafeStr,
    any::{AnyArguments, AnyQueryResult},
    query::{Query, QueryAs, QueryScalar},
};

use super::{SqlxClient, ensure_runtime};
use crate::sqlx::{SqlxError, SqlxRow};
#[cfg(feature = "tracing")]
use crate::telemetry::sqlx as sqlx_trace;

impl SqlxClient {
    /// 创建固定为 SQLx `Any` 后端的参数化查询对象。
    ///
    /// 该方法只调用 SQLx 原生构造函数，不访问数据库。调用方继续使用 SQLx 的 `.bind(...)`、
    /// `.persistent(...)` 等链式 API。SQLx 0.9 默认只接受静态 SQL 字面量；动态 SQL 必须由调用方
    /// 审计后用 `sqlx::AssertSqlSafe` 显式标记，这个标记不会替调用方做转义或注入检查。
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use axutils::sqlx::{SqlxClient, SqlxConfig, SqlxError};
    /// # #[cfg(any(feature = "sqlx", feature = "sqlx-postgres", feature = "sqlx-mysql", feature = "sqlx-sqlite"))]
    /// # async fn example() -> Result<(), SqlxError> {
    /// let client = SqlxClient::connect(SqlxConfig::new("sqlite::memory:")?).await?;
    /// let _query = client.query("SELECT 1");
    /// # Ok(())
    /// # }
    /// ```
    pub fn query<'q>(&self, sql: impl SqlSafeStr) -> Query<'q, Any, AnyArguments> {
        // 仅构造绑定入口；SQL 安全标记及参数编码继续由上游 API 约束。
        sqlx::query::<Any>(sql)
    }

    /// 创建固定为 SQLx `Any` 后端、映射到 `T` 的查询对象。
    ///
    /// 该方法不执行 SQL；`T` 的 `FromRow`、类型兼容性和参数绑定仍由 SQLx 负责。
    /// SQLx 0.9 默认只接受静态 SQL 字面量；动态 SQL 必须由调用方审计后用
    /// `sqlx::AssertSqlSafe` 显式标记，这个标记不会替调用方做转义或注入检查。
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use axutils::sqlx::{SqlxClient, SqlxConfig, SqlxError};
    /// # #[cfg(any(feature = "sqlx", feature = "sqlx-postgres", feature = "sqlx-mysql", feature = "sqlx-sqlite"))]
    /// # async fn example() -> Result<(), SqlxError> {
    /// let client = SqlxClient::connect(SqlxConfig::new("sqlite::memory:")?).await?;
    /// let _query = client.query_as::<(i64,)>("SELECT 1");
    /// # Ok(())
    /// # }
    /// ```
    pub fn query_as<'q, T>(&self, sql: impl SqlSafeStr) -> QueryAs<'q, Any, T, AnyArguments>
    where
        T: for<'r> FromRow<'r, SqlxRow>,
    {
        // 保留调用方的 FromRow 映射，不在构造时取得连接或执行 SQL。
        sqlx::query_as::<Any, T>(sql)
    }

    /// 创建固定为 SQLx `Any` 后端、读取第一列为 `T` 的查询对象。
    ///
    /// 该方法不执行 SQL；标量的 `Decode`/`Type` 兼容性仍由 SQLx 负责。
    /// SQLx 0.9 默认只接受静态 SQL 字面量；动态 SQL 必须由调用方审计后用
    /// `sqlx::AssertSqlSafe` 显式标记，这个标记不会替调用方做转义或注入检查。
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use axutils::sqlx::{SqlxClient, SqlxConfig, SqlxError};
    /// # #[cfg(any(feature = "sqlx", feature = "sqlx-postgres", feature = "sqlx-mysql", feature = "sqlx-sqlite"))]
    /// # async fn example() -> Result<(), SqlxError> {
    /// let client = SqlxClient::connect(SqlxConfig::new("sqlite::memory:")?).await?;
    /// let _query = client.query_scalar::<i64>("SELECT 1");
    /// # Ok(())
    /// # }
    /// ```
    pub fn query_scalar<'q, T>(&self, sql: impl SqlSafeStr) -> QueryScalar<'q, Any, T, AnyArguments>
    where
        (T,): for<'r> FromRow<'r, SqlxRow>,
    {
        // 标量仍按上游第一列解码契约处理，此时不进行 I/O。
        sqlx::query_scalar::<Any, T>(sql)
    }

    /// 执行一个 SQLx `Query` 并返回受 SQLx 定义的影响行数结果。
    ///
    /// SQL 文本和参数仍由 SQLx 处理；底层错误会映射为不含原始 SQL/URL/数据库消息的
    /// [`SqlxError`]。
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use axutils::sqlx::{SqlxClient, SqlxError};
    /// # #[cfg(any(feature = "sqlx", feature = "sqlx-postgres", feature = "sqlx-mysql", feature = "sqlx-sqlite"))]
    /// # async fn example(client: &SqlxClient) -> Result<(), SqlxError> {
    /// client.execute_async(client.query("CREATE TABLE items (id INTEGER)")).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn execute_async<'q>(
        &self,
        query: Query<'q, Any, AnyArguments>,
    ) -> Result<AnyQueryResult, SqlxError> {
        self.run_traced("execute", 0, |_| 0, async {
            query
                .execute(&self.pool)
                .await
                .map_err(|error| SqlxError::from_upstream(&error))
        })
        .await
    }

    /// 读取一个原生 SQLx row；没有结果时返回 [`SqlxError::RowNotFound`]。
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use axutils::sqlx::{SqlxClient, SqlxError};
    /// # #[cfg(any(feature = "sqlx", feature = "sqlx-postgres", feature = "sqlx-mysql", feature = "sqlx-sqlite"))]
    /// # async fn example(client: &SqlxClient) -> Result<(), SqlxError> {
    /// let row = client.fetch_one_async(client.query("SELECT 1")).await?;
    /// # let _ = row;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn fetch_one_async<'q>(
        &self,
        query: Query<'q, Any, AnyArguments>,
    ) -> Result<SqlxRow, SqlxError> {
        self.run_traced(
            "fetch_one",
            0,
            |result| usize::from(result.is_ok()),
            async {
                query
                    .fetch_one(&self.pool)
                    .await
                    .map_err(|error| SqlxError::from_upstream(&error))
            },
        )
        .await
    }

    /// 读取一个映射为 `T` 的 row；没有结果时返回 [`SqlxError::RowNotFound`]。
    ///
    /// `T` 必须实现 `FromRow`，并满足 SQLx 异步查询所需的 `Send + Unpin`。
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use axutils::sqlx::{SqlxClient, SqlxError};
    /// # #[cfg(any(feature = "sqlx", feature = "sqlx-postgres", feature = "sqlx-mysql", feature = "sqlx-sqlite"))]
    /// # async fn example(client: &SqlxClient) -> Result<(), SqlxError> {
    /// let row: (i64,) = client.fetch_one_as_async(client.query_as::<(i64,)>("SELECT 1")).await?;
    /// # let _ = row;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn fetch_one_as_async<'q, T>(
        &self,
        query: QueryAs<'q, Any, T, AnyArguments>,
    ) -> Result<T, SqlxError>
    where
        T: Send + Unpin + for<'r> FromRow<'r, SqlxRow>,
    {
        self.run_traced(
            "fetch_one_as",
            0,
            |result| usize::from(result.is_ok()),
            async {
                query
                    .fetch_one(&self.pool)
                    .await
                    .map_err(|error| SqlxError::from_upstream(&error))
            },
        )
        .await
    }

    /// 最多读取一个原生 row；没有结果时返回 `None`。
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use axutils::sqlx::{SqlxClient, SqlxError};
    /// # #[cfg(any(feature = "sqlx", feature = "sqlx-postgres", feature = "sqlx-mysql", feature = "sqlx-sqlite"))]
    /// # async fn example(client: &SqlxClient) -> Result<(), SqlxError> {
    /// let row = client.fetch_optional_async(client.query("SELECT 1 WHERE 0")).await?;
    /// # let _ = row;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn fetch_optional_async<'q>(
        &self,
        query: Query<'q, Any, AnyArguments>,
    ) -> Result<Option<SqlxRow>, SqlxError> {
        self.run_traced(
            "fetch_optional",
            0,
            |result| usize::from(result.as_ref().ok().is_some_and(Option::is_some)),
            async {
                query
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(|error| SqlxError::from_upstream(&error))
            },
        )
        .await
    }

    /// 最多读取一个映射为 `T` 的 row；没有结果时返回 `None`。
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use axutils::sqlx::{SqlxClient, SqlxError};
    /// # #[cfg(any(feature = "sqlx", feature = "sqlx-postgres", feature = "sqlx-mysql", feature = "sqlx-sqlite"))]
    /// # async fn example(client: &SqlxClient) -> Result<(), SqlxError> {
    /// let row: Option<(i64,)> = client
    ///     .fetch_optional_as_async(client.query_as::<(i64,)>("SELECT 1 WHERE 0"))
    ///     .await?;
    /// # let _ = row;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn fetch_optional_as_async<'q, T>(
        &self,
        query: QueryAs<'q, Any, T, AnyArguments>,
    ) -> Result<Option<T>, SqlxError>
    where
        T: Send + Unpin + for<'r> FromRow<'r, SqlxRow>,
    {
        self.run_traced(
            "fetch_optional_as",
            0,
            |result| usize::from(result.as_ref().ok().is_some_and(Option::is_some)),
            async {
                query
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(|error| SqlxError::from_upstream(&error))
            },
        )
        .await
    }

    /// 逐行收集原生 row，并在消费第 `max_rows + 1` 行时返回 [`SqlxError::RowLimitExceeded`]。
    ///
    /// 不会调用无界的 SQLx `fetch_all`；刚好达到上限仍成功，超限后立即停止 stream 并释放连接。
    /// 上限只限制返回行数，不限制单行字段大小。
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use axutils::sqlx::{SqlxClient, SqlxError};
    /// # #[cfg(any(feature = "sqlx", feature = "sqlx-postgres", feature = "sqlx-mysql", feature = "sqlx-sqlite"))]
    /// # async fn example(client: &SqlxClient) -> Result<(), SqlxError> {
    /// let rows = client.fetch_all_async(client.query("SELECT 1")).await?;
    /// # let _ = rows;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn fetch_all_async<'q>(
        &self,
        query: Query<'q, Any, AnyArguments>,
    ) -> Result<Vec<SqlxRow>, SqlxError> {
        self.run_traced(
            "fetch_all",
            self.max_rows,
            observed_vec_rows,
            collect_bounded_rows(query.fetch(&self.pool), self.max_rows),
        )
        .await
    }

    /// 逐行收集映射为 `T` 的结果，并在消费第 `max_rows + 1` 行时返回限制错误。
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use axutils::sqlx::{SqlxClient, SqlxError};
    /// # #[cfg(any(feature = "sqlx", feature = "sqlx-postgres", feature = "sqlx-mysql", feature = "sqlx-sqlite"))]
    /// # async fn example(client: &SqlxClient) -> Result<(), SqlxError> {
    /// let rows: Vec<(i64,)> = client
    ///     .fetch_all_as_async(client.query_as::<(i64,)>("SELECT 1"))
    ///     .await?;
    /// # let _ = rows;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn fetch_all_as_async<'q, T>(
        &self,
        query: QueryAs<'q, Any, T, AnyArguments>,
    ) -> Result<Vec<T>, SqlxError>
    where
        T: Send + Unpin + for<'r> FromRow<'r, SqlxRow>,
    {
        self.run_traced(
            "fetch_all_as",
            self.max_rows,
            observed_vec_rows,
            collect_bounded_rows(query.fetch(&self.pool), self.max_rows),
        )
        .await
    }

    /// 读取标量查询的第一列；无行时返回 [`SqlxError::RowNotFound`]。
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use axutils::sqlx::{SqlxClient, SqlxError};
    /// # #[cfg(any(feature = "sqlx", feature = "sqlx-postgres", feature = "sqlx-mysql", feature = "sqlx-sqlite"))]
    /// # async fn example(client: &SqlxClient) -> Result<(), SqlxError> {
    /// let value: i64 = client.fetch_scalar_async(client.query_scalar::<i64>("SELECT 1")).await?;
    /// # let _ = value;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn fetch_scalar_async<'q, T>(
        &self,
        query: QueryScalar<'q, Any, T, AnyArguments>,
    ) -> Result<T, SqlxError>
    where
        T: Send + Unpin,
        (T,): for<'r> FromRow<'r, SqlxRow>,
    {
        self.run_traced(
            "fetch_scalar",
            0,
            |result| usize::from(result.is_ok()),
            async {
                query
                    .fetch_one(&self.pool)
                    .await
                    .map_err(|error| SqlxError::from_upstream(&error))
            },
        )
        .await
    }

    /// 统一执行 runtime 检查、查询 future 与条件化脱敏观测，消除 8 个查询入口的重复样板。
    async fn run_traced<T, Fut>(
        &self,
        operation: &'static str,
        max_rows: usize,
        observed_rows: impl FnOnce(&Result<T, SqlxError>) -> usize,
        run: Fut,
    ) -> Result<T, SqlxError>
    where
        Fut: Future<Output = Result<T, SqlxError>>,
    {
        // 仅当目标事件至少可能被订阅（WARN 及更细级别）时才采样时钟，减少常规无 tracing 路径的系统调用。
        #[cfg(feature = "tracing")]
        let started = ::tracing::enabled!(target: "axutils::sqlx", ::tracing::Level::WARN)
            .then(std::time::Instant::now);
        let result = match ensure_runtime() {
            Ok(()) => run.await,
            Err(error) => Err(error),
        };
        #[cfg(feature = "tracing")]
        if let Some(started) = started {
            let rows = observed_rows(&result);
            sqlx_trace::record_event(operation, self.driver, rows, max_rows, &result, started);
        }
        #[cfg(not(feature = "tracing"))]
        let _ = (operation, max_rows, observed_rows);
        result
    }
}

/// 统计批量流式查询可安全观测的行数；超限时记录配置上限而非实际未消费行数。
fn observed_vec_rows<T>(result: &Result<Vec<T>, SqlxError>) -> usize {
    match result {
        Ok(rows) => rows.len(),
        Err(SqlxError::RowLimitExceeded { limit }) => *limit,
        Err(_) => 0,
    }
}

/// 逐行收集有界结果，不调用无界 `fetch_all`；第 `max_rows + 1` 行先保留解码错误再报超限。
async fn collect_bounded_rows<T>(
    mut stream: impl Stream<Item = Result<T, UpstreamSqlxError>> + Unpin,
    max_rows: usize,
) -> Result<Vec<T>, SqlxError> {
    let mut rows = Vec::new();
    // 错误或超限时会丢弃 stream 并归还连接；刚好达到上限仍返回成功。
    while let Some(result) = stream.next().await {
        let row = result.map_err(|error| SqlxError::from_upstream(&error))?;
        if rows.len() == max_rows {
            return Err(SqlxError::RowLimitExceeded { limit: max_rows });
        }
        rows.push(row);
    }
    Ok(rows)
}
