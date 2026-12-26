//! 与具体驱动 feature 解耦的纯本地 URL 校验与连接池配置。

use std::{borrow::Cow, fmt, time::Duration};

use axutils_core::secret::SecretString;
use url::Url;

use crate::error::SqlError;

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

/// 区分常规连接池与需要锁定唯一连接的 SQLite 库形态。
#[derive(Clone, Copy, PartialEq, Eq)]
enum DatabaseLifetime {
    /// 普通文件或其他数据库驱动，使用常规连接池。
    Persistent,
    /// 空文件名临时库仅对创建它的唯一连接可见。
    Temporary,
    /// 内存库在最后一个连接关闭时即被释放。
    Memory,
}

/// SQL 连接池的本地已校验配置。
///
/// 构造与所有 `with_*` 方法仅做纯本地校验，不访问网络或打开文件；不暴露原始 URL getter，
/// [`fmt::Debug`] 仅输出驱动类别与资源限额，不泄露 URL、用户名、密码或查询参数。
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
            .finish()
    }
}

/// 校验 SQLite 文件名并判定其是否属于内存库或连接级临时库。
fn database_lifetime(serialized_url: &str) -> Result<DatabaseLifetime, SqlError> {
    // 与旧版 `AnyConnectOptions::database_url` 语义一致：从序列化 URL 去除 `sqlite://`/`sqlite:`。
    let database = serialized_url
        .trim_start_matches("sqlite://")
        .trim_start_matches("sqlite:");
    let (name, params) = database.split_once('?').unwrap_or((database, ""));
    let filename = decode_filename_part(name);
    if filename.contains('\0') {
        return Err(SqlError::InvalidConfig { field: "url" });
    }

    let mut memory = false;
    let mut immutable = false;
    let mut vfs = None;
    for (key, value) in sqlite_params(params) {
        match key.as_ref() {
            "mode" if value == "memory" => memory = true,
            "immutable" => immutable = matches!(value.as_ref(), "1" | "true"),
            "vfs" => vfs = Some(value),
            _ => {}
        }
    }

    let mut path = filename.as_ref();
    let uri_path;
    if let Some(uri) = path
        .strip_prefix("file:")
        .filter(|_| !immutable && vfs.is_none())
    {
        let uri = uri.split('#').next().unwrap_or_default();
        let (name, params) = uri.split_once('?').unwrap_or((uri, ""));
        let name = match name.strip_prefix("//") {
            Some(authority_path) => {
                let end = authority_path.find('/').unwrap_or(authority_path.len());
                if !matches!(&authority_path[..end], "" | "localhost") {
                    return Ok(DatabaseLifetime::Persistent);
                }
                &authority_path[end..]
            }
            None => name,
        };
        uri_path = decode_filename_part(name);
        path = uri_path.split('\0').next().unwrap_or_default();
        for (key, value) in sqlite_params(params) {
            match key.split('\0').next() {
                Some("mode") => memory = value.split('\0').next() == Some("memory"),
                Some("vfs") => vfs = Some(value),
                _ => {}
            }
        }
    }

    let memdb = vfs
        .as_deref()
        .is_some_and(|name| name.split('\0').next() == Some("memdb"));
    Ok(match path {
        ":memory:" => DatabaseLifetime::Memory,
        _ if memory || memdb => DatabaseLifetime::Memory,
        "" => DatabaseLifetime::Temporary,
        _ => DatabaseLifetime::Persistent,
    })
}

/// 拆分查询参数并对键值执行一层 `%HH` 百分号解码。
fn sqlite_params(params: &str) -> impl Iterator<Item = (Cow<'_, str>, Cow<'_, str>)> {
    params.split('&').map(|param| {
        let (key, value) = param.split_once('=').unwrap_or((param, ""));
        (decode_filename_part(key), decode_filename_part(value))
    })
}

/// 解码一层 `%HH` 转义（保留字面 `+`；无 `%` 时零拷贝借用）。
fn decode_filename_part(text: &str) -> Cow<'_, str> {
    let Some((prefix, rest)) = text.split_once('%') else {
        return Cow::Borrowed(text);
    };
    let mut bytes = Vec::with_capacity(text.len());
    bytes.extend_from_slice(prefix.as_bytes());
    for part in rest.split('%') {
        if let Some(hex) = part
            .get(..2)
            .filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            bytes.push(byte);
            bytes.extend_from_slice(&part.as_bytes()[2..]);
            continue;
        }
        bytes.push(b'%');
        bytes.extend_from_slice(part.as_bytes());
    }
    Cow::Owned(
        String::from_utf8(bytes)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()),
    )
}

/// 检测已解析 URL 查询参数中（经百分号解码后）是否包含首版未支持的显式 TLS 要求。
fn has_unsupported_tls(url: &Url) -> bool {
    const UNSUPPORTED_TLS_KEYS: [&str; 9] = [
        "sslrootcert",
        "ssl-root-cert",
        "sslcert",
        "ssl-cert",
        "sslkey",
        "ssl-key",
        "tls",
        "tlsmode",
        "tls-mode",
    ];
    url.query_pairs().any(|(key, value)| {
        if key.eq_ignore_ascii_case("sslmode") || key.eq_ignore_ascii_case("ssl-mode") {
            !(value.eq_ignore_ascii_case("disable") || value.eq_ignore_ascii_case("disabled"))
        } else {
            UNSUPPORTED_TLS_KEYS
                .iter()
                .any(|name| key.eq_ignore_ascii_case(name))
        }
    })
}
