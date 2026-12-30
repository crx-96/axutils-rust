//! [`SqlClient<DB>`] 的参数化查询构造、单行/可选/标量查询与有界多行结果集执行方法。

use sqlx::{
    Database, Executor, FromRow, IntoArguments, Pool, SqlSafeStr,
    query::{Query, QueryAs, QueryScalar},
};

use super::{SqlClient, collect_bounded_rows, ensure_runtime, observed_vec_rows};
use crate::{error::SqlError, telemetry};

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

    /// 最多读取一条标量查询的第一列；空结果返回 `Ok(None)`。
    pub async fn fetch_scalar_optional<'q, T>(
        &self,
        query: QueryScalar<'q, DB, T, DB::Arguments>,
    ) -> Result<Option<T>, SqlError>
    where
        T: Send + Unpin,
        (T,): for<'r> FromRow<'r, DB::Row>,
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
            "fetch_scalar_optional",
            self.driver_name,
            rows,
            0,
            &result,
            started,
        );
        result
    }

    /// 有界收集标量查询全部行的第一列；读取到第 `max_rows + 1` 行时返回 [`SqlError::RowLimitExceeded`]。
    pub async fn fetch_all_scalar<'q, T>(
        &self,
        query: QueryScalar<'q, DB, T, DB::Arguments>,
    ) -> Result<Vec<T>, SqlError>
    where
        T: Send + Unpin,
        (T,): for<'r> FromRow<'r, DB::Row>,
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
            "fetch_all_scalar",
            self.driver_name,
            rows,
            self.max_rows,
            &result,
            started,
        );
        result
    }
}
