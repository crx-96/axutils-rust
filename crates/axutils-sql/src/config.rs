//! 与具体驱动 feature 解耦的纯本地 URL 校验、连接池预算与 SQLx 语句日志配置。

use std::{fmt, time::Duration};

use axutils_core::secret::SecretString;
use url::Url;

use crate::{
    error::SqlError,
    url_policy::{DatabaseLifetime, database_lifetime, has_unsupported_tls},
};

/// 普通数据库默认最大连接数。
const DEFAULT_MAX_CONNECTIONS: u32 = 10;
/// 单个客户端允许的最大连接数上界。
const MAX_CONNECTIONS_LIMIT: u32 = 100;
/// 默认连接获取等待预算。
const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(30);
/// 允许的最小连接获取等待预算。
const MIN_ACQUIRE_TIMEOUT: Duration = Duration::from_millis(1);
/// 允许的最大连接获取等待预算。
const MAX_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// 多行查询默认最大收集行数。
const DEFAULT_MAX_ROWS: usize = 1_024;
/// 多行查询可配置的最大行数上界。
const MAX_ROWS_LIMIT: usize = 100_000;
/// 慢 SQL 日志默认耗时阈值（与 SQLx 上游默认 1 秒一致）。
const DEFAULT_SLOW_STATEMENT_THRESHOLD: Duration = Duration::from_secs(1);
/// 慢 SQL 耗时阈值允许配置的最大上界（24 小时）。
const MAX_SLOW_STATEMENT_THRESHOLD: Duration = Duration::from_secs(24 * 60 * 60);

/// 由连接 URL scheme 识别出的固定驱动类别（仅表示语法分类，不代表驱动已编译）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SqlDriver {
    /// PostgreSQL（`postgres://` / `postgresql://`）。
    PostgreSql,
    /// MySQL 或 MariaDB（`mysql://` / `mariadb://`）。
    MySql,
    /// SQLite 文件、临时库或内存库（`sqlite:` / `sqlite://`）。
    Sqlite,
}

impl SqlDriver {
    /// 返回用于脱敏观测事件的稳定小写驱动名。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PostgreSql => "postgres",
            Self::MySql => "mysql",
            Self::Sqlite => "sqlite",
        }
    }
}

/// SQLx 原生语句日志级别（事件 target 为 `sqlx::query`）。
///
/// 默认值为 [`Self::Off`]，避免在生产环境意外记录包含敏感内联字面量的 SQL 文本。
/// 显式开启后，SQLx 驱动会直接发射 `target = "sqlx::query"` 的原生 `tracing` 事件
/// （不依赖 `axutils-sql` 的 `tracing` feature，也不需要 `tracing-log` 桥接），
/// 下游仅需在订阅者过滤规则（例如 `sqlx::query=debug`）中放行对应级别即可输出。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SqlStatementLogLevel {
    /// 关闭 SQLx 原生语句日志（默认）。
    #[default]
    Off,
    /// 以 `error` 级别记录语句日志。
    Error,
    /// 以 `warn` 级别记录语句日志。
    Warn,
    /// 以 `info` 级别记录语句日志。
    Info,
    /// 以 `debug` 级别记录语句日志。
    Debug,
    /// 以 `trace` 级别记录语句日志。
    Trace,
}

impl SqlStatementLogLevel {
    /// 返回稳定的小写级别名称（如 `"off"`、`"debug"`、`"warn"`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }

    /// 转换为 SQLx `ConnectOptions` 所需的 [`log::LevelFilter`]。
    #[cfg_attr(
        not(any(
            feature = "postgres",
            feature = "mysql",
            feature = "sqlite",
            feature = "any"
        )),
        allow(dead_code)
    )]
    pub(crate) const fn to_log_level_filter(self) -> log::LevelFilter {
        match self {
            Self::Off => log::LevelFilter::Off,
            Self::Error => log::LevelFilter::Error,
            Self::Warn => log::LevelFilter::Warn,
            Self::Info => log::LevelFilter::Info,
            Self::Debug => log::LevelFilter::Debug,
            Self::Trace => log::LevelFilter::Trace,
        }
    }
}

impl fmt::Display for SqlStatementLogLevel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// SQL 连接池的本地已校验配置。
///
/// 构造与所有 `with_*` 方法仅做纯本地校验，不访问网络或打开文件；不暴露原始 URL getter，
/// [`fmt::Debug`] 仅输出驱动类别、资源限额与语句日志开关摘要，不泄露 URL、用户名、密码或查询参数。
///
/// 默认禁用 SQLx 原生语句日志（`statement_log_level` 与 `slow_statement_log_level` 均为
/// [`SqlStatementLogLevel::Off`]），仅在显式调用 [`Self::with_statement_log_level`] 或
/// [`Self::with_slow_statement_logging`] 后才会输出 `sqlx::query` 原生 SQL 文本。
#[derive(Clone)]
pub struct SqlConfig {
    /// 原始连接 URL，使用脱敏容器保存，仅在建池阶段显式读取。
    #[cfg_attr(
        not(any(
            feature = "postgres",
            feature = "mysql",
            feature = "sqlite",
            feature = "any"
        )),
        allow(dead_code)
    )]
    url: SecretString,
    /// 解析得到的驱动分类。
    driver: SqlDriver,
    /// 数据库生命周期分类（用于维护 SQLite 单连接不变量）。
    lifetime: DatabaseLifetime,
    /// 最大连接数上限（`1..=100`；SQLite 内存/临时库固定为 `1`）。
    max_connections: u32,
    /// 最小保活连接数（`0..=max_connections`）。
    min_connections: u32,
    /// 获取连接的等待超时（`1ms..=5min`）。
    acquire_timeout: Duration,
    /// `fetch_all` / `fetch_all_as` 最大收集行数（`1..=100_000`）。
    max_rows: usize,
    /// SQLx 普通语句日志级别，默认关闭。
    statement_log_level: SqlStatementLogLevel,
    /// SQLx 慢语句日志级别，默认关闭。
    slow_statement_log_level: SqlStatementLogLevel,
    /// SQLx 慢语句判定阈值（`0..=24h`，默认 `1s`）。
    slow_statement_threshold: Duration,
}

impl SqlConfig {
    /// 从数据库 URL 创建本地已校验配置。
    ///
    /// 支持 `postgres://`、`postgresql://`、`mysql://`、`mariadb://`、`sqlite:` 与
    /// `sqlite://`。首版未开放 TLS 配置，显式要求 TLS 的查询参数会在本地被拒绝；
    /// 驱动解码后含 NUL 字节的 SQLite 文件名亦会在本地被拒绝。
    pub fn new(url: impl AsRef<str>) -> Result<Self, SqlError> {
        let raw = url.as_ref();
        if raw.is_empty() || raw.bytes().any(|b| b.is_ascii_control() || b == b'\0') {
            return Err(SqlError::InvalidConfig { field: "url" });
        }

        let parsed = Url::parse(raw).map_err(|_| SqlError::InvalidConfig { field: "url" })?;
        let driver = match parsed.scheme() {
            "postgres" | "postgresql" => SqlDriver::PostgreSql,
            "mysql" | "mariadb" => SqlDriver::MySql,
            "sqlite" => SqlDriver::Sqlite,
            _ => {
                return Err(SqlError::InvalidConfig {
                    field: "url_scheme",
                });
            }
        };
        // 远端网络数据库 URL 不允许无 authority 的 opaque 形式（如 `postgres:no-slashes`）。
        if matches!(driver, SqlDriver::PostgreSql | SqlDriver::MySql) && parsed.cannot_be_a_base() {
            return Err(SqlError::InvalidConfig { field: "url" });
        }

        // 通过 `url::Url::query_pairs()` 自动执行百分号解码，封堵编码绕过 TLS 拦截。
        if has_unsupported_tls(&parsed) {
            return Err(SqlError::InvalidConfig { field: "tls" });
        }

        let lifetime = if driver == SqlDriver::Sqlite {
            database_lifetime(parsed.as_str())?
        } else {
            DatabaseLifetime::Persistent
        };

        let mut config = Self {
            url: SecretString::new(parsed.as_str()),
            driver,
            lifetime,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            min_connections: 0,
            acquire_timeout: DEFAULT_ACQUIRE_TIMEOUT,
            max_rows: DEFAULT_MAX_ROWS,
            statement_log_level: SqlStatementLogLevel::Off,
            slow_statement_log_level: SqlStatementLogLevel::Off,
            slow_statement_threshold: DEFAULT_SLOW_STATEMENT_THRESHOLD,
        };
        // SQLite 内存库与空文件名临时库必须固定唯一连接，避免状态随换连丢失。
        if config.requires_single_connection() {
            config.max_connections = 1;
        }
        Ok(config)
    }

    /// 设置连接池最大连接数（`1..=100`；SQLite 内存/临时库仅允许 `1`）。
    pub fn with_max_connections(mut self, max_connections: u32) -> Result<Self, SqlError> {
        if !(1..=MAX_CONNECTIONS_LIMIT).contains(&max_connections) {
            return Err(SqlError::InvalidConfig {
                field: "max_connections",
            });
        }
        if self.requires_single_connection() && max_connections != 1 {
            return Err(SqlError::InvalidConfig {
                field: "max_connections",
            });
        }
        if self.min_connections > max_connections {
            return Err(SqlError::InvalidConfig {
                field: "min_connections",
            });
        }
        self.max_connections = max_connections;
        Ok(self)
    }

    /// 设置连接池最小连接数（不能大于 `max_connections`）。
    pub fn with_min_connections(mut self, min_connections: u32) -> Result<Self, SqlError> {
        if min_connections > self.max_connections {
            return Err(SqlError::InvalidConfig {
                field: "min_connections",
            });
        }
        self.min_connections = min_connections;
        Ok(self)
    }

    /// 设置从连接池获取连接的等待预算（`1ms..=5min`）。
    pub fn with_acquire_timeout(mut self, acquire_timeout: Duration) -> Result<Self, SqlError> {
        if !(MIN_ACQUIRE_TIMEOUT..=MAX_ACQUIRE_TIMEOUT).contains(&acquire_timeout) {
            return Err(SqlError::InvalidConfig {
                field: "acquire_timeout",
            });
        }
        self.acquire_timeout = acquire_timeout;
        Ok(self)
    }

    /// 设置 `fetch_all` / `fetch_all_as` 的最大结果行数（`1..=100_000`）。
    pub fn with_max_rows(mut self, max_rows: usize) -> Result<Self, SqlError> {
        if !(1..=MAX_ROWS_LIMIT).contains(&max_rows) {
            return Err(SqlError::InvalidConfig { field: "max_rows" });
        }
        self.max_rows = max_rows;
        Ok(self)
    }

    /// 设置 SQLx 普通语句日志级别（默认 [`SqlStatementLogLevel::Off`]）。
    ///
    /// 注意：非 [`SqlStatementLogLevel::Off`] 时，SQLx 会通过 `target = "sqlx::query"`
    /// 记录原始 SQL 文本（含内联字面量），请仅在受控排障环境开启并配合参数化查询使用。
    #[must_use]
    pub fn with_statement_log_level(mut self, level: SqlStatementLogLevel) -> Self {
        self.statement_log_level = level;
        self
    }

    /// 设置 SQLx 慢语句日志级别与耗时阈值（默认关闭，阈值上界 `24h`）。
    ///
    /// 执行耗时大于等于 `threshold` 的语句会按 `level` 以 `target = "sqlx::query"` 记录；
    /// 允许将 `threshold` 设为 [`Duration::ZERO`] 以对全部语句套用慢语句事件格式。
    /// 若 `threshold` 超过 `24h`，返回 `SqlError::InvalidConfig { field: "slow_statement_threshold" }`。
    pub fn with_slow_statement_logging(
        mut self,
        level: SqlStatementLogLevel,
        threshold: Duration,
    ) -> Result<Self, SqlError> {
        if threshold > MAX_SLOW_STATEMENT_THRESHOLD {
            return Err(SqlError::InvalidConfig {
                field: "slow_statement_threshold",
            });
        }
        self.slow_statement_log_level = level;
        self.slow_statement_threshold = threshold;
        Ok(self)
    }

    /// 返回识别出的驱动类别。
    pub const fn driver(&self) -> SqlDriver {
        self.driver
    }

    /// 返回当前配置是否指向 SQLite 内存数据库。
    pub const fn is_sqlite_memory(&self) -> bool {
        matches!(self.lifetime, DatabaseLifetime::Memory)
    }

    /// 返回当前配置是否需要锁定单一连接以维持数据库状态。
    pub(crate) const fn requires_single_connection(&self) -> bool {
        !matches!(self.lifetime, DatabaseLifetime::Persistent)
    }

    /// 返回已校验的最大连接数。
    pub const fn max_connections(&self) -> u32 {
        self.max_connections
    }

    /// 返回已校验的最小连接数。
    pub const fn min_connections(&self) -> u32 {
        self.min_connections
    }

    /// 返回已校验的获取连接超时。
    pub const fn acquire_timeout(&self) -> Duration {
        self.acquire_timeout
    }

    /// 返回已校验的结果行数上限。
    pub const fn max_rows(&self) -> usize {
        self.max_rows
    }

    /// 返回已配置的 SQLx 普通语句日志级别。
    pub const fn statement_log_level(&self) -> SqlStatementLogLevel {
        self.statement_log_level
    }

    /// 返回已配置的 SQLx 慢语句日志级别。
    pub const fn slow_statement_log_level(&self) -> SqlStatementLogLevel {
        self.slow_statement_log_level
    }

    /// 返回已校验的 SQLx 慢语句耗时阈值。
    pub const fn slow_statement_threshold(&self) -> Duration {
        self.slow_statement_threshold
    }

    /// 供内部驱动后端在建池阶段读取原始 URL。
    #[cfg_attr(
        not(any(
            feature = "postgres",
            feature = "mysql",
            feature = "sqlite",
            feature = "any"
        )),
        allow(dead_code)
    )]
    pub(crate) fn expose_url(&self) -> &str {
        self.url.expose()
    }
}

impl fmt::Debug for SqlConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SqlConfig")
            .field("driver", &self.driver)
            .field("sqlite_memory", &self.is_sqlite_memory())
            .field("max_connections", &self.max_connections)
            .field("min_connections", &self.min_connections)
            .field("acquire_timeout", &self.acquire_timeout)
            .field("max_rows", &self.max_rows)
            .field("statement_log_level", &self.statement_log_level)
            .field("slow_statement_log_level", &self.slow_statement_log_level)
            .field("slow_statement_threshold", &self.slow_statement_threshold)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::SqlStatementLogLevel;

    #[test]
    fn statement_log_level_maps_to_expected_log_filter() {
        let cases = [
            (SqlStatementLogLevel::Off, "off", log::LevelFilter::Off),
            (
                SqlStatementLogLevel::Error,
                "error",
                log::LevelFilter::Error,
            ),
            (SqlStatementLogLevel::Warn, "warn", log::LevelFilter::Warn),
            (SqlStatementLogLevel::Info, "info", log::LevelFilter::Info),
            (
                SqlStatementLogLevel::Debug,
                "debug",
                log::LevelFilter::Debug,
            ),
            (
                SqlStatementLogLevel::Trace,
                "trace",
                log::LevelFilter::Trace,
            ),
        ];
        assert_eq!(SqlStatementLogLevel::default(), SqlStatementLogLevel::Off);
        for (level, name, filter) in cases {
            assert_eq!(level.as_str(), name);
            assert_eq!(level.to_string(), name);
            assert_eq!(level.to_log_level_filter(), filter);
        }
    }
}
