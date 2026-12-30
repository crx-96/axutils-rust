//! 脱敏错误分类、5 字节 ASCII [`SqlState`] 与 [`ErrorMeta`] 契约实现。

use std::{error::Error, fmt, io};

use axutils_core::error::{ErrorCategory, ErrorMeta};
use sqlx::Error as BackendError;

/// 固定 5 字节 ASCII `SQLSTATE` 错误码。
///
/// 仅保存标准 5 字节 ASCII 错误码，绝不包含数据库错误消息、SQL 文本、连接 URL 或业务参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SqlState([u8; 5]);

impl SqlState {
    /// 从字符串切片解析精确 5 字节 ASCII `SQLSTATE`。
    ///
    /// 若长度不为 5 或含有非 ASCII 字节，返回 `None`。
    pub fn from_code(code: &str) -> Option<Self> {
        let bytes = code.as_bytes();
        if bytes.len() == 5 && bytes.is_ascii() {
            let mut buf = [0u8; 5];
            buf.copy_from_slice(bytes);
            Some(Self(buf))
        } else {
            None
        }
    }

    /// 从原生 5 字节数组构造 `SQLSTATE`（全部字节须为 ASCII）。
    pub const fn from_bytes(bytes: [u8; 5]) -> Option<Self> {
        if bytes[0].is_ascii()
            && bytes[1].is_ascii()
            && bytes[2].is_ascii()
            && bytes[3].is_ascii()
            && bytes[4].is_ascii()
        {
            Some(Self(bytes))
        } else {
            None
        }
    }

    /// 从原生 `sqlx::Error` 中提取合法的 5 字节 ASCII `SQLSTATE`；非法或缺失时返回 `None`。
    ///
    /// 仅读取结构化错误码，绝不读取或回显数据库错误消息、SQL 文本或绑定参数。
    pub fn from_sqlx(error: &BackendError) -> Option<Self> {
        error
            .as_database_error()
            .and_then(|db_err| db_err.code())
            .as_deref()
            .and_then(Self::from_code)
    }

    /// 返回底层 5 字节数组。
    pub const fn as_bytes(self) -> [u8; 5] {
        self.0
    }

    /// 以只读 ASCII 字符串切片返回 5 字节 `SQLSTATE`。
    pub fn as_str(&self) -> &str {
        // 构造器已验证全部 5 字节均为 ASCII，必然是合法 UTF-8。
        std::str::from_utf8(&self.0).unwrap_or("00000")
    }

    /// 判断是否为 PostgreSQL 事务冲突码（`40001` 序列化失败或 `40P01` 死锁检测）。
    pub const fn is_postgres_transaction_conflict(self) -> bool {
        matches!(&self.0, b"40001" | b"40P01")
    }

    /// 判断是否为 PostgreSQL 唯一约束冲突 `SQLSTATE`（`23505`）。
    ///
    /// 注意：通用完整性约束违例父类 `23000` 涵盖 `NOT NULL`、外键与唯一冲突，不能仅凭
    /// `SQLSTATE 23000` 判定为唯一约束冲突；请优先使用 [`SqlError::is_unique_violation`]，
    /// 其综合了各驱动精确的 `DatabaseError::is_unique_violation()` 分类（兼容 MySQL `1062`
    /// 与 SQLite 原生唯一约束码）。
    pub const fn is_unique_violation(self) -> bool {
        matches!(&self.0, b"23505")
    }
}

impl fmt::Display for SqlState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// SQLx 底层非数据库失败的稳定脱敏分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SqlTransportErrorKind {
    /// 连接建立、配置或驱动选择失败。
    Connection,
    /// 连接获取或底层 I/O 超时。
    Timeout,
    /// 协议解析或协议状态错误。
    Protocol,
    /// 无法提取更多细节的服务端失败响应。
    Server,
    /// 底层网络 I/O 失败。
    Network,
    /// 结果行解码失败。
    Decode,
    /// 结果列索引越界、列名缺失或类型元数据缺失。
    Column,
    /// 参数编码失败。
    Encode,
    /// TLS 握手或校验失败。
    Tls,
    /// 底层异步数据库工作线程异常退出。
    WorkerCrashed,
    /// 未归入上述类别的其他传输失败。
    Other,
}

impl fmt::Display for SqlTransportErrorKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Connection => "connection",
            Self::Timeout => "timeout",
            Self::Protocol => "protocol",
            Self::Server => "server",
            Self::Network => "network",
            Self::Decode => "decode",
            Self::Column => "column",
            Self::Encode => "encode",
            Self::Tls => "tls",
            Self::WorkerCrashed => "worker_crashed",
            Self::Other => "other",
        })
    }
}

/// SQL 配置、运行时、连接池、查询、受管事务与脱敏数据库错误。
///
/// 全链路脱敏：[`fmt::Display`]、[`fmt::Debug`] 均不输出 URL、用户名、密码、SQL 文本、
/// 业务参数或数据库消息正文；[`Error::source`] 恒返回 `None`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SqlError {
    /// 本地配置校验失败（仅携带固定字段名）。
    InvalidConfig {
        /// 无效配置的固定字段分类，如 `"url"`、`"url_scheme"`、`"tls"`、`"driver"` 或 `"max_rows"`。
        field: &'static str,
    },
    /// 异步操作必须在已有的 Tokio runtime 上下文中调用。
    RuntimeRequired,
    /// 查询要求至少返回一行，但结果为空。
    RowNotFound,
    /// 结果行数超过配置的最大行数上限。
    RowLimitExceeded {
        /// 允许的最大行数预算。
        limit: usize,
    },
    /// 从连接池获取连接超时。
    PoolAcquireTimeout,
    /// 连接池已被关闭。
    PoolClosed,
    /// 事务开启或保存点操作失败。
    TransactionFailed,
    /// 数据库服务端返回了结构化错误，仅保留可选 5 字节 ASCII [`SqlState`] 与唯一性冲突标记。
    Database {
        /// 可选的 5 字节 ASCII `SQLSTATE`（SQLite 等非 5 字节数字码时为 `None`）。
        sql_state: Option<SqlState>,
        /// 原生 `DatabaseError::is_unique_violation()` 分类结果（兼容 PostgreSQL/MySQL/SQLite）。
        unique_violation: bool,
    },
    /// SQLx 底层非数据库传输失败的稳定分类。
    Transport(SqlTransportErrorKind),
}

impl SqlError {
    /// 若为数据库错误且携带合法 5 字节 ASCII `SQLSTATE`，返回该错误码。
    pub const fn sql_state(&self) -> Option<SqlState> {
        match self {
            Self::Database { sql_state, .. } => *sql_state,
            _ => None,
        }
    }

    /// 判断是否为 PostgreSQL 事务冲突（`40001` 序列化失败或 `40P01` 死锁检测）。
    pub const fn is_postgres_transaction_conflict(&self) -> bool {
        match self {
            Self::Database {
                sql_state: Some(state),
                ..
            } => state.is_postgres_transaction_conflict(),
            _ => false,
        }
    }

    /// 判断是否为唯一性约束冲突（覆盖 PostgreSQL/标准 `23505` 及驱动显式标记为
    /// `ErrorKind::UniqueViolation` 的冲突，不将通用 `23000` 误判为唯一冲突）。
    pub const fn is_unique_violation(&self) -> bool {
        match self {
            Self::Database {
                sql_state,
                unique_violation,
            } => {
                *unique_violation
                    || match sql_state {
                        Some(state) => state.is_unique_violation(),
                        None => false,
                    }
            }
            _ => false,
        }
    }

    /// 判断错误是否属于明确的基础设施不可用类别。
    ///
    /// 包含 [`Self::PoolAcquireTimeout`]、[`Self::PoolClosed`] 及底层传输的
    /// [`SqlTransportErrorKind::Timeout`]、[`SqlTransportErrorKind::Network`] 与
    /// [`SqlTransportErrorKind::WorkerCrashed`]。
    pub const fn is_infrastructure_unavailable(&self) -> bool {
        matches!(
            self,
            Self::PoolAcquireTimeout
                | Self::PoolClosed
                | Self::Transport(
                    SqlTransportErrorKind::Timeout
                        | SqlTransportErrorKind::Network
                        | SqlTransportErrorKind::WorkerCrashed
                )
        )
    }

    /// 将原生 `sqlx::Error` 分类为脱敏 [`SqlError`]，丢弃所有原始文本与错误链。
    ///
    /// 适合在使用原生 `sqlx::Row` 或受管事务 `into_inner()` 后，继续以统一脱敏错误模型
    /// 进行分类与日志记录。
    pub fn from_sqlx(error: &BackendError) -> Self {
        Self::from_upstream(error)
    }

    /// 将原生 SQLx 错误收敛为脱敏 [`SqlError`]，丢弃所有原始文本与错误链。
    pub(crate) fn from_upstream(error: &BackendError) -> Self {
        match error {
            BackendError::RowNotFound => Self::RowNotFound,
            BackendError::PoolTimedOut => Self::PoolAcquireTimeout,
            BackendError::PoolClosed => Self::PoolClosed,
            BackendError::BeginFailed | BackendError::InvalidSavePointStatement => {
                Self::TransactionFailed
            }
            BackendError::Io(io_err) => {
                Self::Transport(if io_err.kind() == io::ErrorKind::TimedOut {
                    SqlTransportErrorKind::Timeout
                } else {
                    SqlTransportErrorKind::Network
                })
            }
            BackendError::Database(db_err) => {
                // 只读取结构化错误码与唯一性分类，绝不读取或格式化 message()/Display。
                let sql_state = db_err.code().as_deref().and_then(SqlState::from_code);
                let unique_violation = db_err.is_unique_violation();
                Self::Database {
                    sql_state,
                    unique_violation,
                }
            }
            BackendError::Tls(_) => Self::Transport(SqlTransportErrorKind::Tls),
            BackendError::Protocol(_) => Self::Transport(SqlTransportErrorKind::Protocol),
            BackendError::Encode(_) => Self::Transport(SqlTransportErrorKind::Encode),
            BackendError::Decode(_) | BackendError::ColumnDecode { .. } => {
                Self::Transport(SqlTransportErrorKind::Decode)
            }
            BackendError::ColumnIndexOutOfBounds { .. }
            | BackendError::ColumnNotFound(_)
            | BackendError::TypeNotFound { .. } => Self::Transport(SqlTransportErrorKind::Column),
            BackendError::WorkerCrashed => Self::Transport(SqlTransportErrorKind::WorkerCrashed),
            BackendError::Configuration(_) | BackendError::InvalidArgument(_) => {
                Self::Transport(SqlTransportErrorKind::Connection)
            }
            BackendError::AnyDriverError(_) => Self::Transport(SqlTransportErrorKind::Other),
            _ => Self::Transport(SqlTransportErrorKind::Other),
        }
    }
}

impl From<&BackendError> for SqlError {
    fn from(error: &BackendError) -> Self {
        Self::from_sqlx(error)
    }
}

/// 判断原生 `sqlx::Error` 是否表示唯一性约束冲突（兼容 PostgreSQL `23505`、MySQL `1062` 与 SQLite）。
///
/// 仅读取驱动结构化唯一性标记与 5 字节 ASCII `SQLSTATE`，不解析数据库错误消息文本。
pub fn is_unique_violation(error: &BackendError) -> bool {
    SqlError::from_sqlx(error).is_unique_violation()
}

impl fmt::Display for SqlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { field } => {
                write!(formatter, "invalid SQL configuration field: {field}")
            }
            Self::RuntimeRequired => formatter.write_str("SQL async API requires a Tokio runtime"),
            Self::RowNotFound => formatter.write_str("no rows returned by the SQL query"),
            Self::RowLimitExceeded { limit } => {
                write!(formatter, "SQL query result exceeds the row limit {limit}")
            }
            Self::PoolAcquireTimeout => formatter.write_str("SQL pool acquire timed out"),
            Self::PoolClosed => formatter.write_str("SQL connection pool is closed"),
            Self::TransactionFailed => formatter.write_str("SQL transaction failed"),
            Self::Database {
                sql_state: Some(state),
                ..
            } => write!(formatter, "SQL database error (sqlstate={state})"),
            Self::Database {
                sql_state: None, ..
            } => formatter.write_str("SQL database error"),
            Self::Transport(kind) => write!(formatter, "SQL transport failed: {kind}"),
        }
    }
}

impl Error for SqlError {}

impl ErrorMeta for SqlError {
    fn category(&self) -> ErrorCategory {
        match self {
            Self::InvalidConfig { .. } | Self::RuntimeRequired => ErrorCategory::Config,
            Self::RowNotFound | Self::RowLimitExceeded { .. } => ErrorCategory::InvalidInput,
            Self::PoolAcquireTimeout => ErrorCategory::Timeout,
            Self::PoolClosed => ErrorCategory::Unavailable,
            Self::TransactionFailed => ErrorCategory::Conflict,
            Self::Database { .. }
                if self.is_postgres_transaction_conflict() || self.is_unique_violation() =>
            {
                ErrorCategory::Conflict
            }
            Self::Database { .. } => ErrorCategory::Internal,
            Self::Transport(SqlTransportErrorKind::Timeout) => ErrorCategory::Timeout,
            Self::Transport(
                SqlTransportErrorKind::Network
                | SqlTransportErrorKind::Connection
                | SqlTransportErrorKind::WorkerCrashed,
            ) => ErrorCategory::Unavailable,
            Self::Transport(SqlTransportErrorKind::Tls) => ErrorCategory::Auth,
            Self::Transport(
                SqlTransportErrorKind::Protocol
                | SqlTransportErrorKind::Decode
                | SqlTransportErrorKind::Column
                | SqlTransportErrorKind::Encode,
            ) => ErrorCategory::Codec,
            Self::Transport(SqlTransportErrorKind::Server | SqlTransportErrorKind::Other) => {
                ErrorCategory::Internal
            }
        }
    }

    fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidConfig { .. } => "sql_invalid_config",
            Self::RuntimeRequired => "sql_runtime_required",
            Self::RowNotFound => "sql_row_not_found",
            Self::RowLimitExceeded { .. } => "sql_row_limit_exceeded",
            Self::PoolAcquireTimeout => "sql_pool_acquire_timeout",
            Self::PoolClosed => "sql_pool_closed",
            Self::TransactionFailed => "sql_transaction_failed",
            Self::Database { .. } if self.is_postgres_transaction_conflict() => {
                "sql_transaction_conflict"
            }
            Self::Database { .. } if self.is_unique_violation() => "sql_unique_violation",
            Self::Database { .. } => "sql_database_error",
            Self::Transport(SqlTransportErrorKind::Connection) => "sql_transport_connection",
            Self::Transport(SqlTransportErrorKind::Timeout) => "sql_transport_timeout",
            Self::Transport(SqlTransportErrorKind::Protocol) => "sql_transport_protocol",
            Self::Transport(SqlTransportErrorKind::Server) => "sql_transport_server",
            Self::Transport(SqlTransportErrorKind::Network) => "sql_transport_network",
            Self::Transport(SqlTransportErrorKind::Decode) => "sql_transport_decode",
            Self::Transport(SqlTransportErrorKind::Column) => "sql_transport_column",
            Self::Transport(SqlTransportErrorKind::Encode) => "sql_transport_encode",
            Self::Transport(SqlTransportErrorKind::Tls) => "sql_transport_tls",
            Self::Transport(SqlTransportErrorKind::WorkerCrashed) => "sql_transport_worker_crashed",
            Self::Transport(SqlTransportErrorKind::Other) => "sql_transport_other",
        }
    }

    /// 仅对可恢复的事务冲突、池获取超时与底层网络/超时故障返回 `true`。
    ///
    /// `PoolClosed` 与映射自配置/参数错误的 `Transport(Connection)` 均属永久性故障，返回 `false`。
    fn is_retryable(&self) -> bool {
        self.is_postgres_transaction_conflict()
            || matches!(
                self,
                Self::PoolAcquireTimeout
                    | Self::Transport(
                        SqlTransportErrorKind::Timeout | SqlTransportErrorKind::Network
                    )
            )
    }
}
