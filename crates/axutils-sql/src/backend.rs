//! 封闭的数据库后端建池契约，统一驱动 `SqlClient<DB>` 的连接池建立与驱动校验。

#[cfg(any(
    feature = "postgres",
    feature = "mysql",
    feature = "sqlite",
    feature = "any"
))]
use sqlx::pool::PoolOptions;
use sqlx::{Database, Pool};

use crate::{config::SqlConfig, error::SqlError};

/// 按 [`SqlConfig`] 装配 SQLx [`PoolOptions`]；对 SQLite 内存/临时库禁用回收与预检 ping。
#[cfg(any(
    feature = "postgres",
    feature = "mysql",
    feature = "sqlite",
    feature = "any"
))]
fn build_pool_options<DB: Database>(config: &SqlConfig) -> PoolOptions<DB> {
    let options = PoolOptions::<DB>::new()
        .max_connections(config.max_connections())
        .min_connections(config.min_connections())
        .acquire_timeout(config.acquire_timeout());
    // 唯一连接持有数据库状态，空闲淘汰或 checkout ping 取消都会丢失状态。
    if config.requires_single_connection() {
        options
            .idle_timeout(None)
            .max_lifetime(None)
            .test_before_acquire(false)
    } else {
        options
    }
}

/// 私有封闭模块：定义各数据库后端的建池实现。
pub(crate) mod sealed {
    use std::future::Future;

    use super::*;

    /// 封闭后端契约，仅由本 crate 为已启用的驱动实现。
    pub trait SqlBackend: Database {
        /// 校验驱动匹配性并异步建立 SQLx 连接池。
        fn connect_pool(
            config: SqlConfig,
        ) -> impl Future<Output = Result<Pool<Self>, SqlError>> + Send;
    }
}

#[cfg(feature = "postgres")]
impl sealed::SqlBackend for sqlx::Postgres {
    async fn connect_pool(config: SqlConfig) -> Result<Pool<Self>, SqlError> {
        use std::str::FromStr;

        use sqlx::{ConnectOptions, postgres::PgConnectOptions};

        use crate::config::SqlDriver;

        if config.driver() != SqlDriver::PostgreSql {
            return Err(SqlError::InvalidConfig { field: "driver" });
        }
        let options = PgConnectOptions::from_str(config.expose_url())
            .map_err(|_| SqlError::InvalidConfig { field: "url" })?
            .disable_statement_logging();
        build_pool_options::<Self>(&config)
            .connect_with(options)
            .await
            .map_err(|error| SqlError::from_upstream(&error))
    }
}

#[cfg(feature = "mysql")]
impl sealed::SqlBackend for sqlx::MySql {
    async fn connect_pool(config: SqlConfig) -> Result<Pool<Self>, SqlError> {
        use std::str::FromStr;

        use sqlx::{ConnectOptions, mysql::MySqlConnectOptions};

        use crate::config::SqlDriver;

        if config.driver() != SqlDriver::MySql {
            return Err(SqlError::InvalidConfig { field: "driver" });
        }
        let options = MySqlConnectOptions::from_str(config.expose_url())
            .map_err(|_| SqlError::InvalidConfig { field: "url" })?
            .disable_statement_logging();
        build_pool_options::<Self>(&config)
            .connect_with(options)
            .await
            .map_err(|error| SqlError::from_upstream(&error))
    }
}

#[cfg(feature = "sqlite")]
impl sealed::SqlBackend for sqlx::Sqlite {
    async fn connect_pool(config: SqlConfig) -> Result<Pool<Self>, SqlError> {
        use std::str::FromStr;

        use sqlx::{ConnectOptions, sqlite::SqliteConnectOptions};

        use crate::config::SqlDriver;

        if config.driver() != SqlDriver::Sqlite {
            return Err(SqlError::InvalidConfig { field: "driver" });
        }
        let options = SqliteConnectOptions::from_str(config.expose_url())
            .map_err(|_| SqlError::InvalidConfig { field: "url" })?
            .disable_statement_logging();
        build_pool_options::<Self>(&config)
            .connect_with(options)
            .await
            .map_err(|error| SqlError::from_upstream(&error))
    }
}

#[cfg(feature = "any")]
mod any_driver {
    use std::{str::FromStr, sync::Once};

    use sqlx::{ConnectOptions, Pool, any, any::AnyConnectOptions};

    use super::{build_pool_options, sealed::SqlBackend};
    use crate::{config::SqlConfig, error::SqlError};

    /// 进程内仅安装一次 SQLx 默认 Any drivers，避免并发重复注册。
    static DEFAULT_DRIVERS: Once = Once::new();

    impl SqlBackend for sqlx::Any {
        async fn connect_pool(config: SqlConfig) -> Result<Pool<Self>, SqlError> {
            DEFAULT_DRIVERS.call_once(any::install_default_drivers);
            let options = AnyConnectOptions::from_str(config.expose_url())
                .map_err(|_| SqlError::InvalidConfig { field: "url" })?
                .disable_statement_logging();
            build_pool_options::<Self>(&config)
                .connect_with(options)
                .await
                .map_err(|error| SqlError::from_upstream(&error))
        }
    }
}
