//! 封闭的数据库后端建池契约，统一驱动 `SqlClient<DB>` 的连接池建立与驱动校验。

#[cfg(any(
    feature = "postgres",
    feature = "mysql",
    feature = "sqlite",
    feature = "any"
))]
use std::time::Duration;

#[cfg(any(
    feature = "postgres",
    feature = "mysql",
    feature = "sqlite",
    feature = "any"
))]
use sqlx::{ConnectOptions, pool::PoolOptions};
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

/// 按 [`SqlConfig`] 为驱动连接选项应用普通与慢查询 SQLx 语句日志级别。
#[cfg(any(
    feature = "postgres",
    feature = "mysql",
    feature = "sqlite",
    feature = "any"
))]
fn apply_statement_logging<O: ConnectOptions>(options: O, config: &SqlConfig) -> O {
    let level = config.statement_log_level().to_log_level_filter();
    let slow_level = config.slow_statement_log_level().to_log_level_filter();
    match (level, slow_level) {
        (log::LevelFilter::Off, log::LevelFilter::Off) => options.disable_statement_logging(),
        // SQLx 对普通与慢查询采用互斥分支（`elapsed >= slow_statements_duration`）；
        // 仅启用普通语句日志时用 `Duration::MAX` 避免长耗时语句落入 `slow == Off` 被静默吞掉。
        (regular, log::LevelFilter::Off) => options
            .log_statements(regular)
            .log_slow_statements(regular, Duration::MAX),
        (regular, slow) => options
            .log_statements(regular)
            .log_slow_statements(slow, config.slow_statement_threshold()),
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

        use sqlx::postgres::PgConnectOptions;

        use crate::config::SqlDriver;

        if config.driver() != SqlDriver::PostgreSql {
            return Err(SqlError::InvalidConfig { field: "driver" });
        }
        let options = apply_statement_logging(
            PgConnectOptions::from_str(config.expose_url())
                .map_err(|_| SqlError::InvalidConfig { field: "url" })?,
            &config,
        );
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

        use sqlx::mysql::MySqlConnectOptions;

        use crate::config::SqlDriver;

        if config.driver() != SqlDriver::MySql {
            return Err(SqlError::InvalidConfig { field: "driver" });
        }
        let options = apply_statement_logging(
            MySqlConnectOptions::from_str(config.expose_url())
                .map_err(|_| SqlError::InvalidConfig { field: "url" })?,
            &config,
        );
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

        use sqlx::sqlite::SqliteConnectOptions;

        use crate::config::SqlDriver;

        if config.driver() != SqlDriver::Sqlite {
            return Err(SqlError::InvalidConfig { field: "driver" });
        }
        let options = apply_statement_logging(
            SqliteConnectOptions::from_str(config.expose_url())
                .map_err(|_| SqlError::InvalidConfig { field: "url" })?,
            &config,
        );
        build_pool_options::<Self>(&config)
            .connect_with(options)
            .await
            .map_err(|error| SqlError::from_upstream(&error))
    }
}

#[cfg(feature = "any")]
mod any_driver {
    use std::{str::FromStr, sync::Once};

    use sqlx::{Pool, any, any::AnyConnectOptions};

    use super::{apply_statement_logging, build_pool_options, sealed::SqlBackend};
    use crate::{config::SqlConfig, error::SqlError};

    /// 进程内仅安装一次 SQLx 默认 Any drivers，避免并发重复注册。
    static DEFAULT_DRIVERS: Once = Once::new();

    impl SqlBackend for sqlx::Any {
        async fn connect_pool(config: SqlConfig) -> Result<Pool<Self>, SqlError> {
            DEFAULT_DRIVERS.call_once(any::install_default_drivers);
            let options = apply_statement_logging(
                AnyConnectOptions::from_str(config.expose_url())
                    .map_err(|_| SqlError::InvalidConfig { field: "url" })?,
                &config,
            );
            build_pool_options::<Self>(&config)
                .connect_with(options)
                .await
                .map_err(|error| SqlError::from_upstream(&error))
        }
    }
}

#[cfg(all(test, feature = "any"))]
mod tests {
    use std::{str::FromStr, time::Duration};

    use sqlx::any::AnyConnectOptions;

    use super::apply_statement_logging;
    use crate::config::{SqlConfig, SqlStatementLogLevel};

    #[test]
    fn apply_statement_logging_propagates_off_regular_and_slow_settings() {
        let default_cfg = SqlConfig::new("sqlite::memory:").unwrap();
        let default_opts = apply_statement_logging(
            AnyConnectOptions::from_str("sqlite::memory:").unwrap(),
            &default_cfg,
        );
        assert_eq!(
            default_opts.log_settings.statements_level,
            log::LevelFilter::Off
        );
        assert_eq!(
            default_opts.log_settings.slow_statements_level,
            log::LevelFilter::Off
        );

        let regular_only_cfg = SqlConfig::new("sqlite::memory:")
            .unwrap()
            .with_statement_log_level(SqlStatementLogLevel::Info)
            .with_slow_statement_logging(SqlStatementLogLevel::Off, Duration::ZERO)
            .unwrap();
        let regular_only_opts = apply_statement_logging(
            AnyConnectOptions::from_str("sqlite::memory:").unwrap(),
            &regular_only_cfg,
        );
        assert_eq!(
            regular_only_opts.log_settings.statements_level,
            log::LevelFilter::Info
        );
        assert_eq!(
            regular_only_opts.log_settings.slow_statements_level,
            log::LevelFilter::Info
        );
        assert_eq!(
            regular_only_opts.log_settings.slow_statements_duration,
            Duration::MAX
        );

        let tuned_cfg = SqlConfig::new("sqlite::memory:")
            .unwrap()
            .with_statement_log_level(SqlStatementLogLevel::Debug)
            .with_slow_statement_logging(SqlStatementLogLevel::Warn, Duration::from_millis(250))
            .unwrap();
        let tuned_opts = apply_statement_logging(
            AnyConnectOptions::from_str("sqlite::memory:").unwrap(),
            &tuned_cfg,
        );
        assert_eq!(
            tuned_opts.log_settings.statements_level,
            log::LevelFilter::Debug
        );
        assert_eq!(
            tuned_opts.log_settings.slow_statements_level,
            log::LevelFilter::Warn
        );
        assert_eq!(
            tuned_opts.log_settings.slow_statements_duration,
            Duration::from_millis(250)
        );
    }
}
