//! 泛型强类型与动态 SQLx 客户端 [`SqlClient<DB>`]。

use std::fmt;

use futures_util::{Stream, StreamExt};
#[cfg(all(test, feature = "sqlite"))]
use sqlx::pool::PoolOptions;
use sqlx::{
    Database, Error as UpstreamError, Executor, FromRow, IntoArguments, Pool, SqlSafeStr,
    query::{Query, QueryAs, QueryScalar},
};
use tokio::runtime::Handle;

use crate::{
    backend::sealed::SqlBackend, config::SqlConfig, error::SqlError, telemetry,
    transaction::SqlTransaction,
};

/// 可廉价克隆的 SQLx 异步连接池客户端。
///
/// 泛型参数 `DB` 在编译期锁定驱动类型（如 [`crate::PgClient`]、[`crate::MySqlClient`]、
/// [`crate::SqliteClient`]），同时兼容动态 [`crate::AnySqlClient`]。全部异步方法均已移除
/// `_async` 后缀，且要求在现有 Tokio runtime 上下文中调用。
pub struct SqlClient<DB: Database> {
    /// 共享连接池句柄。
    pool: Pool<DB>,
    /// 多行查询默认最大收集行数上限。
    max_rows: usize,
    /// 用于脱敏观测事件的固定驱动名。
    driver_name: &'static str,
}

impl<DB: Database> Clone for SqlClient<DB> {
    fn clone(&self) -> Self {
        Self {
            pool: self.pool.clone(),
            max_rows: self.max_rows,
            driver_name: self.driver_name,
        }
    }
}

impl<DB: Database> fmt::Debug for SqlClient<DB> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SqlClient")
            .field("driver", &self.driver_name)
            .field("max_rows", &self.max_rows)
            .field("is_closed", &self.is_closed())
            .finish()
    }
}

impl<DB: SqlBackend> SqlClient<DB> {
    /// 按已校验的 [`SqlConfig`] 建立连接池。
    ///
    /// 调用前必须处于 Tokio runtime 上下文；若未检测到 runtime，立即返回
    /// [`SqlError::RuntimeRequired`] 而不触发任何 I/O。
    pub async fn connect(config: SqlConfig) -> Result<Self, SqlError> {
        let started = telemetry::start_timer();
        let driver_name = config.driver().as_str();
        let max_rows = config.max_rows();
        let result = async {
            ensure_runtime()?;
            let pool = DB::connect_pool(config).await?;
            Ok(Self {
                pool,
                max_rows,
                driver_name,
            })
        }
        .await;
        telemetry::record_result("connect", driver_name, 0, max_rows, &result, started);
        result
    }
}

impl<DB: Database> SqlClient<DB> {
    /// 构造绑定当前驱动类型的参数化查询对象（不访问数据库）。
    pub fn query<'q>(&self, sql: impl SqlSafeStr) -> Query<'q, DB, DB::Arguments> {
        sqlx::query::<DB>(sql)
    }

    /// 构造映射到 `T` 的参数化查询对象（不访问数据库）。
    pub fn query_as<'q, T>(&self, sql: impl SqlSafeStr) -> QueryAs<'q, DB, T, DB::Arguments>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        sqlx::query_as::<DB, T>(sql)
    }

    /// 构造读取第一列标量 `T` 的参数化查询对象（不访问数据库）。
    pub fn query_scalar<'q, T>(&self, sql: impl SqlSafeStr) -> QueryScalar<'q, DB, T, DB::Arguments>
    where
        (T,): for<'r> FromRow<'r, DB::Row>,
    {
        sqlx::query_scalar::<DB, T>(sql)
    }

    /// 执行 SQL 语句并返回影响行数结果。
    pub async fn execute<'q>(
        &self,
        query: Query<'q, DB, DB::Arguments>,
    ) -> Result<DB::QueryResult, SqlError>
    where
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e Pool<DB>: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => query
                .execute(&self.pool)
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        telemetry::record_result("execute", self.driver_name, 0, 0, &result, started);
        result
    }

    /// 读取一行原生结果；空结果返回 [`SqlError::RowNotFound`]。
    pub async fn fetch_one<'q>(
        &self,
        query: Query<'q, DB, DB::Arguments>,
    ) -> Result<DB::Row, SqlError>
    where
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e Pool<DB>: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => query
                .fetch_one(&self.pool)
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        let rows = usize::from(result.is_ok());
        telemetry::record_result("fetch_one", self.driver_name, rows, 0, &result, started);
        result
    }

    /// 读取一行并映射为 `T`；空结果返回 [`SqlError::RowNotFound`]。
    pub async fn fetch_one_as<'q, T>(
        &self,
        query: QueryAs<'q, DB, T, DB::Arguments>,
    ) -> Result<T, SqlError>
    where
        T: Send + Unpin + for<'r> FromRow<'r, DB::Row>,
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e Pool<DB>: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => query
                .fetch_one(&self.pool)
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        let rows = usize::from(result.is_ok());
        telemetry::record_result("fetch_one_as", self.driver_name, rows, 0, &result, started);
        result
    }

    /// 最多读取一行原生结果；空结果返回 `Ok(None)`。
    pub async fn fetch_optional<'q>(
        &self,
        query: Query<'q, DB, DB::Arguments>,
    ) -> Result<Option<DB::Row>, SqlError>
    where
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e Pool<DB>: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => query
                .fetch_optional(&self.pool)
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        let rows = usize::from(result.as_ref().ok().is_some_and(Option::is_some));
        telemetry::record_result(
            "fetch_optional",
            self.driver_name,
            rows,
            0,
            &result,
            started,
        );
        result
    }

    /// 最多读取一行并映射为 `T`；空结果返回 `Ok(None)`。
    pub async fn fetch_optional_as<'q, T>(
        &self,
        query: QueryAs<'q, DB, T, DB::Arguments>,
    ) -> Result<Option<T>, SqlError>
    where
        T: Send + Unpin + for<'r> FromRow<'r, DB::Row>,
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e Pool<DB>: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => query
                .fetch_optional(&self.pool)
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        let rows = usize::from(result.as_ref().ok().is_some_and(Option::is_some));
        telemetry::record_result(
            "fetch_optional_as",
            self.driver_name,
            rows,
            0,
            &result,
            started,
        );
        result
    }

    /// 有界收集全部原生结果行；读取到第 `max_rows + 1` 行时返回 [`SqlError::RowLimitExceeded`]。
    pub async fn fetch_all<'q>(
        &self,
        query: Query<'q, DB, DB::Arguments>,
    ) -> Result<Vec<DB::Row>, SqlError>
    where
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e Pool<DB>: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => collect_bounded_rows(query.fetch(&self.pool), self.max_rows).await,
            Err(error) => Err(error),
        };
        let rows = observed_vec_rows(&result);
        telemetry::record_result(
            "fetch_all",
            self.driver_name,
            rows,
            self.max_rows,
            &result,
            started,
        );
        result
    }

    /// 有界收集全部映射结果行；读取到第 `max_rows + 1` 行时返回 [`SqlError::RowLimitExceeded`]。
    pub async fn fetch_all_as<'q, T>(
        &self,
        query: QueryAs<'q, DB, T, DB::Arguments>,
    ) -> Result<Vec<T>, SqlError>
    where
        T: Send + Unpin + for<'r> FromRow<'r, DB::Row>,
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e Pool<DB>: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => collect_bounded_rows(query.fetch(&self.pool), self.max_rows).await,
            Err(error) => Err(error),
        };
        let rows = observed_vec_rows(&result);
        telemetry::record_result(
            "fetch_all_as",
            self.driver_name,
            rows,
            self.max_rows,
            &result,
            started,
        );
        result
    }

    /// 读取标量查询的第一列；空结果返回 [`SqlError::RowNotFound`]。
    pub async fn fetch_scalar<'q, T>(
        &self,
        query: QueryScalar<'q, DB, T, DB::Arguments>,
    ) -> Result<T, SqlError>
    where
        T: Send + Unpin,
        (T,): for<'r> FromRow<'r, DB::Row>,
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e Pool<DB>: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => query
                .fetch_one(&self.pool)
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        let rows = usize::from(result.is_ok());
        telemetry::record_result("fetch_scalar", self.driver_name, rows, 0, &result, started);
        result
    }

    /// 开启继承当前 `max_rows` 截断上限的受管事务 [`SqlTransaction`]。
    pub async fn begin(&self) -> Result<SqlTransaction<'static, DB>, SqlError> {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => self
                .pool
                .begin()
                .await
                .map(|tx| SqlTransaction::new(tx, self.max_rows, self.driver_name))
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        telemetry::record_result("begin", self.driver_name, 0, 0, &result, started);
        result
    }

    /// 优雅关闭共享连接池并等待完成。
    pub async fn close(&self) -> Result<(), SqlError> {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => {
                self.pool.close().await;
                Ok(())
            }
            Err(error) => Err(error),
        };
        telemetry::record_result("close", self.driver_name, 0, 0, &result, started);
        result
    }

    /// 判断共享连接池是否已进入关闭状态。
    pub fn is_closed(&self) -> bool {
        self.pool.is_closed()
    }

    /// 返回客户端配置的 `fetch_all` / `fetch_all_as` 行数上限。
    pub const fn max_rows(&self) -> usize {
        self.max_rows
    }

    /// 仅用于内部测试检查底层连接池配置不变量。
    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn pool_options(&self) -> &PoolOptions<DB> {
        self.pool.options()
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::SqlClient;
    use crate::config::SqlConfig;

    #[tokio::test]
    async fn sqlite_memory_and_temp_pools_lock_single_connection() {
        for url in [
            "sqlite::memory:",
            "sqlite://axutils-pool-contract?mode=memory",
            "sqlite:",
            "sqlite:file:",
        ] {
            let client = SqlClient::<sqlx::Sqlite>::connect(SqlConfig::new(url).unwrap())
                .await
                .unwrap();
            let options = client.pool_options();
            assert_eq!(options.get_max_connections(), 1, "{url}");
            assert_eq!(options.get_idle_timeout(), None, "{url}");
            assert_eq!(options.get_max_lifetime(), None, "{url}");
            assert!(!options.get_test_before_acquire(), "{url}");
            client.close().await.unwrap();
        }
    }
}

/// 检查当前线程是否处于 Tokio runtime 上下文中。
pub(crate) fn ensure_runtime() -> Result<(), SqlError> {
    Handle::try_current()
        .map(|_| ())
        .map_err(|_| SqlError::RuntimeRequired)
}

/// 统计批量查询可安全记录的观测行数。
pub(crate) fn observed_vec_rows<T>(result: &Result<Vec<T>, SqlError>) -> usize {
    match result {
        Ok(rows) => rows.len(),
        Err(SqlError::RowLimitExceeded { limit }) => *limit,
        Err(_) => 0,
    }
}

/// 逐行收集有界结果流，在消费到第 `max_rows + 1` 行时立即中断并释放连接。
///
/// 尾行若发生解码错误会优先返回解码错误而非行数超限，保持与旧版语义完全一致。
pub(crate) async fn collect_bounded_rows<T>(
    mut stream: impl Stream<Item = Result<T, UpstreamError>> + Unpin,
    max_rows: usize,
) -> Result<Vec<T>, SqlError> {
    let mut rows = Vec::new();
    while let Some(item) = stream.next().await {
        let row = item.map_err(|error| SqlError::from_upstream(&error))?;
        if rows.len() == max_rows {
            return Err(SqlError::RowLimitExceeded { limit: max_rows });
        }
        rows.push(row);
    }
    Ok(rows)
}
