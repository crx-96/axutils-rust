//! 继承 `max_rows` 截断上限与脱敏错误语义的受管数据库事务 [`SqlTransaction`]。

use std::fmt;

use sqlx::{
    Database, Executor, FromRow, IntoArguments, SqlSafeStr, Transaction,
    query::{Query, QueryAs, QueryScalar},
};

use crate::{
    client::{collect_bounded_rows, ensure_runtime, observed_vec_rows},
    error::SqlError,
    telemetry,
};

/// 受管的 SQLx 数据库事务，自动继承创建它的 [`crate::SqlClient`] 的 `max_rows` 上限。
///
/// 所有查询、执行、提交与回滚错误均会转换为脱敏 [`SqlError`]；若在未显式调用
/// [`Self::commit`] 的情况下被析构，底层 SQLx 事务会自动触发回滚兜底。
pub struct SqlTransaction<'c, DB: Database> {
    /// 底层原生 SQLx 事务句柄。
    inner: Transaction<'c, DB>,
    /// 从父客户端继承的多行查询行数上限。
    max_rows: usize,
    /// 用于脱敏观测事件的固定驱动名。
    driver_name: &'static str,
}

impl<DB: Database> fmt::Debug for SqlTransaction<'_, DB> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SqlTransaction")
            .field("driver", &self.driver_name)
            .field("max_rows", &self.max_rows)
            .finish_non_exhaustive()
    }
}

impl<'c, DB: Database> SqlTransaction<'c, DB> {
    /// 由 [`crate::SqlClient::begin`] 构造受管事务实例。
    pub(crate) fn new(
        inner: Transaction<'c, DB>,
        max_rows: usize,
        driver_name: &'static str,
    ) -> Self {
        Self {
            inner,
            max_rows,
            driver_name,
        }
    }

    /// 返回当前事务继承的最大结果行数上限。
    pub const fn max_rows(&self) -> usize {
        self.max_rows
    }

    /// 构造绑定当前驱动类型的参数化查询对象。
    pub fn query<'q>(&self, sql: impl SqlSafeStr) -> Query<'q, DB, DB::Arguments> {
        sqlx::query::<DB>(sql)
    }

    /// 构造映射到 `T` 的参数化查询对象。
    pub fn query_as<'q, T>(&self, sql: impl SqlSafeStr) -> QueryAs<'q, DB, T, DB::Arguments>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        sqlx::query_as::<DB, T>(sql)
    }

    /// 构造读取第一列标量 `T` 的参数化查询对象。
    pub fn query_scalar<'q, T>(&self, sql: impl SqlSafeStr) -> QueryScalar<'q, DB, T, DB::Arguments>
    where
        (T,): for<'r> FromRow<'r, DB::Row>,
    {
        sqlx::query_scalar::<DB, T>(sql)
    }

    /// 在当前事务内执行 SQL 语句并返回影响行数结果。
    pub async fn execute<'q>(
        &mut self,
        query: Query<'q, DB, DB::Arguments>,
    ) -> Result<DB::QueryResult, SqlError>
    where
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e mut DB::Connection: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => query
                .execute(&mut *self.inner)
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        telemetry::record_result("tx_execute", self.driver_name, 0, 0, &result, started);
        result
    }

    /// 在当前事务内读取一行原生结果。
    pub async fn fetch_one<'q>(
        &mut self,
        query: Query<'q, DB, DB::Arguments>,
    ) -> Result<DB::Row, SqlError>
    where
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e mut DB::Connection: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => query
                .fetch_one(&mut *self.inner)
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        let rows = usize::from(result.is_ok());
        telemetry::record_result("tx_fetch_one", self.driver_name, rows, 0, &result, started);
        result
    }

    /// 在当前事务内读取一行并映射为 `T`。
    pub async fn fetch_one_as<'q, T>(
        &mut self,
        query: QueryAs<'q, DB, T, DB::Arguments>,
    ) -> Result<T, SqlError>
    where
        T: Send + Unpin + for<'r> FromRow<'r, DB::Row>,
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e mut DB::Connection: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => query
                .fetch_one(&mut *self.inner)
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        let rows = usize::from(result.is_ok());
        telemetry::record_result(
            "tx_fetch_one_as",
            self.driver_name,
            rows,
            0,
            &result,
            started,
        );
        result
    }

    /// 在当前事务内最多读取一行原生结果。
    pub async fn fetch_optional<'q>(
        &mut self,
        query: Query<'q, DB, DB::Arguments>,
    ) -> Result<Option<DB::Row>, SqlError>
    where
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e mut DB::Connection: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => query
                .fetch_optional(&mut *self.inner)
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        let rows = usize::from(result.as_ref().ok().is_some_and(Option::is_some));
        telemetry::record_result(
            "tx_fetch_optional",
            self.driver_name,
            rows,
            0,
            &result,
            started,
        );
        result
    }

    /// 在当前事务内最多读取一行并映射为 `T`；空结果返回 `Ok(None)`。
    pub async fn fetch_optional_as<'q, T>(
        &mut self,
        query: QueryAs<'q, DB, T, DB::Arguments>,
    ) -> Result<Option<T>, SqlError>
    where
        T: Send + Unpin + for<'r> FromRow<'r, DB::Row>,
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e mut DB::Connection: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => query
                .fetch_optional(&mut *self.inner)
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        let rows = usize::from(result.as_ref().ok().is_some_and(Option::is_some));
        telemetry::record_result(
            "tx_fetch_optional_as",
            self.driver_name,
            rows,
            0,
            &result,
            started,
        );
        result
    }

    /// 在当前事务内有界收集全部原生结果行（受 `self.max_rows` 截断约束）。
    pub async fn fetch_all<'q>(
        &mut self,
        query: Query<'q, DB, DB::Arguments>,
    ) -> Result<Vec<DB::Row>, SqlError>
    where
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e mut DB::Connection: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => collect_bounded_rows(query.fetch(&mut *self.inner), self.max_rows).await,
            Err(error) => Err(error),
        };
        let rows = observed_vec_rows(&result);
        telemetry::record_result(
            "tx_fetch_all",
            self.driver_name,
            rows,
            self.max_rows,
            &result,
            started,
        );
        result
    }

    /// 在当前事务内有界收集全部映射结果行（受 `self.max_rows` 截断约束）。
    pub async fn fetch_all_as<'q, T>(
        &mut self,
        query: QueryAs<'q, DB, T, DB::Arguments>,
    ) -> Result<Vec<T>, SqlError>
    where
        T: Send + Unpin + for<'r> FromRow<'r, DB::Row>,
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e mut DB::Connection: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => collect_bounded_rows(query.fetch(&mut *self.inner), self.max_rows).await,
            Err(error) => Err(error),
        };
        let rows = observed_vec_rows(&result);
        telemetry::record_result(
            "tx_fetch_all_as",
            self.driver_name,
            rows,
            self.max_rows,
            &result,
            started,
        );
        result
    }

    /// 在当前事务内读取标量查询的第一列。
    pub async fn fetch_scalar<'q, T>(
        &mut self,
        query: QueryScalar<'q, DB, T, DB::Arguments>,
    ) -> Result<T, SqlError>
    where
        T: Send + Unpin,
        (T,): for<'r> FromRow<'r, DB::Row>,
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e mut DB::Connection: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => query
                .fetch_one(&mut *self.inner)
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        let rows = usize::from(result.is_ok());
        telemetry::record_result(
            "tx_fetch_scalar",
            self.driver_name,
            rows,
            0,
            &result,
            started,
        );
        result
    }

    /// 在当前事务内最多读取一条标量查询的第一列；空结果返回 `Ok(None)`。
    pub async fn fetch_scalar_optional<'q, T>(
        &mut self,
        query: QueryScalar<'q, DB, T, DB::Arguments>,
    ) -> Result<Option<T>, SqlError>
    where
        T: Send + Unpin,
        (T,): for<'r> FromRow<'r, DB::Row>,
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e mut DB::Connection: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => query
                .fetch_optional(&mut *self.inner)
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        let rows = usize::from(result.as_ref().ok().is_some_and(Option::is_some));
        telemetry::record_result(
            "tx_fetch_scalar_optional",
            self.driver_name,
            rows,
            0,
            &result,
            started,
        );
        result
    }

    /// 在当前事务内有界收集标量查询全部行的第一列（受 `self.max_rows` 截断约束）。
    pub async fn fetch_all_scalar<'q, T>(
        &mut self,
        query: QueryScalar<'q, DB, T, DB::Arguments>,
    ) -> Result<Vec<T>, SqlError>
    where
        T: Send + Unpin,
        (T,): for<'r> FromRow<'r, DB::Row>,
        DB::Arguments: IntoArguments<DB>,
        for<'e> &'e mut DB::Connection: Executor<'e, Database = DB>,
    {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => collect_bounded_rows(query.fetch(&mut *self.inner), self.max_rows).await,
            Err(error) => Err(error),
        };
        let rows = observed_vec_rows(&result);
        telemetry::record_result(
            "tx_fetch_all_scalar",
            self.driver_name,
            rows,
            self.max_rows,
            &result,
            started,
        );
        result
    }

    /// 提交当前事务，错误经脱敏后返回 [`SqlError`]。
    pub async fn commit(self) -> Result<(), SqlError> {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => self
                .inner
                .commit()
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        telemetry::record_result("tx_commit", self.driver_name, 0, 0, &result, started);
        result
    }

    /// 显式回滚当前事务，错误经脱敏后返回 [`SqlError`]。
    pub async fn rollback(self) -> Result<(), SqlError> {
        let started = telemetry::start_timer();
        let result = match ensure_runtime() {
            Ok(()) => self
                .inner
                .rollback()
                .await
                .map_err(|error| SqlError::from_upstream(&error)),
            Err(error) => Err(error),
        };
        telemetry::record_result("tx_rollback", self.driver_name, 0, 0, &result, started);
        result
    }

    /// 提取底层原生 SQLx 事务句柄（仅在确需调用原生扩展 API 时使用）。
    pub fn into_inner(self) -> Transaction<'c, DB> {
        self.inner
    }
}
