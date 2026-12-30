//! `axutils-sql` 集成测试：覆盖本地配置、脱敏 `ErrorMeta`、5 字节 `SqlState`、
//! 离线 `SqlWireStub`（PostgreSQL/MySQL）、SQLite CRUD/受管事务/限额、全局作用域与脱敏日志。

use std::{error::Error as _, time::Duration};

use axutils_core::error::{ErrorCategory, ErrorMeta};
use axutils_sql::{
    SqlConfig, SqlDriver, SqlError, SqlState, SqlStatementLogLevel, SqlTransportErrorKind,
};

#[test]
fn sql_config_offline_validation_and_redaction() {
    let pg = SqlConfig::new(
        "postgres://user:super-secret@example.invalid/db?sslmode=disable&application_name=hidden",
    )
    .unwrap();
    assert_eq!(pg.driver(), SqlDriver::PostgreSql);
    assert_eq!(pg.driver().as_str(), "postgres");
    assert_eq!(pg.max_connections(), 10);
    assert_eq!(pg.min_connections(), 0);
    assert_eq!(pg.acquire_timeout(), Duration::from_secs(30));
    assert_eq!(pg.max_rows(), 1_024);
    assert_eq!(pg.statement_log_level(), SqlStatementLogLevel::Off);
    assert_eq!(pg.slow_statement_log_level(), SqlStatementLogLevel::Off);
    assert_eq!(pg.slow_statement_threshold(), Duration::from_secs(1));
    assert!(!pg.is_sqlite_memory());

    let dbg = format!("{pg:?}");
    assert!(dbg.contains("PostgreSql"));
    assert!(dbg.contains("statement_log_level: Off"));
    assert!(dbg.contains("slow_statement_log_level: Off"));
    for secret in [
        "postgres://",
        "user",
        "super-secret",
        "example.invalid",
        "hidden",
    ] {
        assert!(!dbg.contains(secret), "Debug 泄露了 `{secret}`: {dbg}");
    }

    assert_eq!(
        SqlConfig::new("postgresql://localhost/db")
            .unwrap()
            .driver(),
        SqlDriver::PostgreSql
    );
    assert_eq!(
        SqlConfig::new("mysql://localhost/db").unwrap().driver(),
        SqlDriver::MySql
    );
    assert_eq!(
        SqlConfig::new("mariadb://localhost/db").unwrap().driver(),
        SqlDriver::MySql
    );
    assert_eq!(
        SqlConfig::new("sqlite://file.db").unwrap().driver(),
        SqlDriver::Sqlite
    );
    assert_eq!(
        SqlConfig::new("ftp://localhost/db").unwrap_err(),
        SqlError::InvalidConfig {
            field: "url_scheme"
        }
    );
    assert_eq!(
        SqlConfig::new("").unwrap_err(),
        SqlError::InvalidConfig { field: "url" }
    );
    assert_eq!(
        SqlConfig::new("sqlite").unwrap_err(),
        SqlError::InvalidConfig { field: "url" }
    );
    assert_eq!(
        SqlConfig::new("sqlite:a\nb").unwrap_err(),
        SqlError::InvalidConfig { field: "url" }
    );
    // 非法 URL 语法与网络数据库 opaque 形式均在本地拒绝。
    for bad_url in [
        "postgres://host:notaport/db",
        "postgres:no-slashes",
        "mysql://[bad-ipv6]/db",
    ] {
        assert_eq!(
            SqlConfig::new(bad_url).unwrap_err(),
            SqlError::InvalidConfig { field: "url" },
            "{bad_url}"
        );
    }

    // 显式 TLS 参数（含百分号编码绕过）本地拒绝。
    for url in [
        "postgres://localhost/db?sslmode=require",
        "postgres://localhost/db?%73slmode=require",
        "postgres://localhost/db?%74ls=true",
        "mysql://localhost/db?ssl-mode=VERIFY_IDENTITY",
        "postgres://localhost/db?sslrootcert=/path/ca.crt",
        "postgres://localhost/db?tls=true",
    ] {
        assert_eq!(
            SqlConfig::new(url).unwrap_err(),
            SqlError::InvalidConfig { field: "tls" },
            "{url}"
        );
    }

    // 驱动解码后含 NUL 字节的 SQLite 文件名本地拒绝。
    for url in [
        "sqlite:db%00suffix",
        "sqlite:file:db%00suffix",
        "sqlite:db%00suffix?vfs=memdb",
    ] {
        assert_eq!(
            SqlConfig::new(url).unwrap_err(),
            SqlError::InvalidConfig { field: "url" },
            "{url}"
        );
    }

    // Builder 边界与跨字段约束。
    let file_cfg = SqlConfig::new("sqlite://file.db").unwrap();
    assert_eq!(
        file_cfg.clone().with_max_connections(0).unwrap_err(),
        SqlError::InvalidConfig {
            field: "max_connections"
        }
    );
    assert_eq!(
        file_cfg.clone().with_max_connections(101).unwrap_err(),
        SqlError::InvalidConfig {
            field: "max_connections"
        }
    );
    assert_eq!(
        file_cfg.clone().with_min_connections(11).unwrap_err(),
        SqlError::InvalidConfig {
            field: "min_connections"
        }
    );
    assert_eq!(
        file_cfg
            .clone()
            .with_acquire_timeout(Duration::ZERO)
            .unwrap_err(),
        SqlError::InvalidConfig {
            field: "acquire_timeout"
        }
    );
    assert_eq!(
        file_cfg.clone().with_max_rows(0).unwrap_err(),
        SqlError::InvalidConfig { field: "max_rows" }
    );
    assert_eq!(
        file_cfg.clone().with_max_rows(100_001).unwrap_err(),
        SqlError::InvalidConfig { field: "max_rows" }
    );
    let tuned = file_cfg
        .with_max_connections(4)
        .unwrap()
        .with_min_connections(2)
        .unwrap()
        .with_acquire_timeout(Duration::from_secs(5))
        .unwrap()
        .with_max_rows(50)
        .unwrap();
    assert_eq!(
        tuned.with_max_connections(1).unwrap_err(),
        SqlError::InvalidConfig {
            field: "min_connections"
        }
    );

    // 语句日志级别与慢查询阈值边界校验。
    let log_cfg = SqlConfig::new("postgres://user:top-secret@example.invalid/db")
        .unwrap()
        .with_statement_log_level(SqlStatementLogLevel::Debug)
        .with_slow_statement_logging(SqlStatementLogLevel::Warn, Duration::from_millis(200))
        .unwrap();
    assert_eq!(log_cfg.statement_log_level(), SqlStatementLogLevel::Debug);
    assert_eq!(
        log_cfg.slow_statement_log_level(),
        SqlStatementLogLevel::Warn
    );
    assert_eq!(
        log_cfg.slow_statement_threshold(),
        Duration::from_millis(200)
    );
    let log_dbg = format!("{log_cfg:?}");
    assert!(log_dbg.contains("statement_log_level: Debug"));
    assert!(log_dbg.contains("slow_statement_log_level: Warn"));
    assert!(!log_dbg.contains("top-secret"));

    let zero_slow = SqlConfig::new("sqlite::memory:")
        .unwrap()
        .with_slow_statement_logging(SqlStatementLogLevel::Info, Duration::ZERO)
        .unwrap();
    assert_eq!(zero_slow.slow_statement_threshold(), Duration::ZERO);

    let max_slow = SqlConfig::new("sqlite::memory:")
        .unwrap()
        .with_slow_statement_logging(
            SqlStatementLogLevel::Error,
            Duration::from_secs(24 * 60 * 60),
        )
        .unwrap();
    assert_eq!(
        max_slow.slow_statement_threshold(),
        Duration::from_secs(24 * 60 * 60)
    );
    assert_eq!(
        SqlConfig::new("sqlite::memory:")
            .unwrap()
            .with_slow_statement_logging(
                SqlStatementLogLevel::Warn,
                Duration::from_secs(24 * 60 * 60) + Duration::from_nanos(1),
            )
            .unwrap_err(),
        SqlError::InvalidConfig {
            field: "slow_statement_threshold"
        }
    );
    assert_eq!(SqlStatementLogLevel::default(), SqlStatementLogLevel::Off);
    assert_eq!(SqlStatementLogLevel::Trace.as_str(), "trace");
}

#[test]
fn sql_config_preserves_sqlite_single_connection_invariants() {
    for (url, memory) in [
        ("sqlite::memory:", true),
        ("sqlite:%3Amemory%3A", true),
        ("sqlite:%66ile:%253Amemory%253A", true),
        ("sqlite:file:", false),
        ("sqlite:", false),
        ("sqlite://", false),
        ("sqlite:file:?cache=private", false),
        ("sqlite:file::memory:", true),
        ("sqlite:file:axutils-db%3Fmode=memory", true),
        ("sqlite://axutils-memdb?vfs=memdb", true),
        ("sqlite:file:axutils-memdb%3Fvfs=memdb%2500%25FF", true),
        ("sqlite:file:axutils-db#fragment?mode=memory", true),
        ("sqlite:file:%3Amemory%3A%2500suffix", true),
        ("sqlite:file://localhost", false),
    ] {
        let cfg = SqlConfig::new(url).unwrap();
        assert_eq!(cfg.is_sqlite_memory(), memory, "{url}");
        assert_eq!(cfg.max_connections(), 1, "{url}");
        assert!(cfg.clone().with_max_connections(1).is_ok());
        assert_eq!(
            cfg.clone().with_max_connections(2).unwrap_err(),
            SqlError::InvalidConfig {
                field: "max_connections"
            }
        );
    }

    for url in [
        "sqlite://file.db",
        "sqlite:file:named.db",
        "sqlite:file:?immutable=true",
        "sqlite:db?vfs=memdb&vfs=other",
        "sqlite:file:db%3Fvfs=memdb?immutable=true",
        "sqlite:///dir/:memory:",
        "sqlite::MEMORY:",
    ] {
        let cfg = SqlConfig::new(url).unwrap();
        assert_eq!(cfg.max_connections(), 10, "{url}");
        assert!(cfg.with_max_connections(2).is_ok(), "{url}");
    }
}

#[test]
fn sql_state_and_error_meta_redaction_contracts() {
    let conflict = SqlState::from_code("40001").unwrap();
    assert_eq!(conflict.as_bytes(), *b"40001");
    assert_eq!(conflict.as_str(), "40001");
    assert_eq!(conflict.to_string(), "40001");
    assert!(conflict.is_postgres_transaction_conflict());
    assert!(!conflict.is_unique_violation());

    let deadlock = SqlState::from_bytes(*b"40P01").unwrap();
    assert!(deadlock.is_postgres_transaction_conflict());
    assert!(!deadlock.is_unique_violation());

    let unique_pg = SqlState::from_code("23505").unwrap();
    assert!(!unique_pg.is_postgres_transaction_conflict());
    assert!(unique_pg.is_unique_violation());

    assert!(SqlState::from_code("4000").is_none());
    assert!(SqlState::from_code("400010").is_none());
    assert!(SqlState::from_code("4000é").is_none());
    assert!(SqlState::from_bytes([0xFF, b'0', b'0', b'0', b'0']).is_none());

    let err_conflict = SqlError::Database {
        sql_state: Some(conflict),
        unique_violation: false,
    };
    assert_eq!(err_conflict.sql_state(), Some(conflict));
    assert!(err_conflict.is_postgres_transaction_conflict());
    assert!(!err_conflict.is_unique_violation());
    assert_eq!(err_conflict.category(), ErrorCategory::Conflict);
    assert_eq!(err_conflict.error_code(), "sql_transaction_conflict");
    assert!(err_conflict.is_retryable());
    assert!(!err_conflict.is_infrastructure_unavailable());
    assert!(err_conflict.source().is_none());
    assert!(err_conflict.to_string().contains("40001"));

    let err_unique = SqlError::Database {
        sql_state: Some(unique_pg),
        unique_violation: false,
    };
    assert!(err_unique.is_unique_violation());
    assert_eq!(err_unique.category(), ErrorCategory::Conflict);
    assert_eq!(err_unique.error_code(), "sql_unique_violation");
    assert!(!err_unique.is_retryable());

    let err_other_db = SqlError::Database {
        sql_state: None,
        unique_violation: false,
    };
    assert_eq!(err_other_db.category(), ErrorCategory::Internal);
    assert_eq!(err_other_db.error_code(), "sql_database_error");
    assert_eq!(err_other_db.to_string(), "SQL database error");

    // 通用 SQLSTATE 23000 不能单独判定为唯一约束冲突（由驱动级 unique_violation 精确判断）。
    assert!(!SqlState::from_code("23000").unwrap().is_unique_violation());

    for error in [
        SqlError::PoolAcquireTimeout,
        SqlError::Transport(SqlTransportErrorKind::Timeout),
        SqlError::Transport(SqlTransportErrorKind::Network),
    ] {
        assert!(error.is_infrastructure_unavailable(), "{error:?}");
        assert!(error.is_retryable(), "{error:?}");
        assert!(error.source().is_none());
    }
    // PoolClosed 仍属基础设施不可用，但不可重新打开故不可重试。
    assert!(SqlError::PoolClosed.is_infrastructure_unavailable());
    assert!(!SqlError::PoolClosed.is_retryable());
    assert!(!SqlError::Transport(SqlTransportErrorKind::Connection).is_retryable());

    for error in [
        SqlError::InvalidConfig { field: "url" },
        SqlError::RuntimeRequired,
        SqlError::RowNotFound,
        SqlError::RowLimitExceeded { limit: 5 },
        SqlError::TransactionFailed,
        SqlError::Transport(SqlTransportErrorKind::Tls),
        SqlError::Transport(SqlTransportErrorKind::Protocol),
        SqlError::Transport(SqlTransportErrorKind::Decode),
        SqlError::Transport(SqlTransportErrorKind::Encode),
        SqlError::Transport(SqlTransportErrorKind::Server),
        SqlError::Transport(SqlTransportErrorKind::Other),
    ] {
        assert!(!error.is_infrastructure_unavailable(), "{error:?}");
        assert!(error.source().is_none());
        let text = format!("{error} | {error:?}");
        assert!(!text.contains("postgres://"));
        assert!(!text.contains("secret"));
    }
    assert!(SqlError::PoolAcquireTimeout.is_timeout());
}

#[cfg(feature = "postgres")]
mod postgres_tests {
    use std::{borrow::Cow, error::Error as StdError, fmt, io};

    use axutils_sql::{PgClient, SqlConfig, SqlError, SqlState, is_postgres_transaction_conflict};
    use axutils_testkit::sql::SqlWireStub;
    use sqlx::{
        Error as BackendError,
        error::{DatabaseError, ErrorKind},
    };

    #[derive(Debug)]
    struct CodedDatabaseError {
        code: Option<&'static str>,
    }

    impl fmt::Display for CodedDatabaseError {
        fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
            panic!("分类器严禁格式化数据库错误消息")
        }
    }
    impl StdError for CodedDatabaseError {}
    impl DatabaseError for CodedDatabaseError {
        fn message(&self) -> &str {
            panic!("分类器严禁读取数据库错误消息正文")
        }
        fn code(&self) -> Option<Cow<'_, str>> {
            self.code.map(Cow::Borrowed)
        }
        fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn StdError + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> ErrorKind {
            ErrorKind::Other
        }
    }

    #[test]
    fn postgres_classifier_matches_only_exact_conflict_sqlstates() {
        for code in ["40001", "40P01"] {
            let err = BackendError::Database(Box::new(CodedDatabaseError { code: Some(code) }));
            assert!(is_postgres_transaction_conflict(&err));
        }
        for code in [
            None,
            Some(""),
            Some("23505"),
            Some("40p01"),
            Some("40001 x"),
        ] {
            let err = BackendError::Database(Box::new(CodedDatabaseError { code }));
            assert!(!is_postgres_transaction_conflict(&err));
        }
        assert!(!is_postgres_transaction_conflict(
            &BackendError::RowNotFound
        ));
        assert!(!is_postgres_transaction_conflict(&BackendError::Io(
            io::Error::from(io::ErrorKind::TimedOut)
        )));
    }

    #[tokio::test]
    async fn pg_client_rejects_mismatched_driver_scheme() {
        let cfg = SqlConfig::new("mysql://stub:stub@127.0.0.1:1/stub").unwrap();
        assert_eq!(
            PgClient::connect(cfg).await.unwrap_err(),
            SqlError::InvalidConfig { field: "driver" }
        );
    }

    #[tokio::test]
    async fn pg_wire_stub_extracts_sqlstate_and_redacts_message() {
        for (state, expect_conflict, expect_unique) in [
            (*b"40001", true, false),
            (*b"40P01", true, false),
            (*b"23505", false, true),
            (*b"42P01", false, false),
        ] {
            let stub =
                SqlWireStub::start_postgres_error(state, "SENSITIVE_SQL_AND_PARAM_SECRET_VALUE");
            let cfg = SqlConfig::new(stub.postgres_url())
                .unwrap()
                .with_acquire_timeout(std::time::Duration::from_secs(2))
                .unwrap();
            let err = PgClient::connect(cfg).await.unwrap_err();
            assert_eq!(err.sql_state(), SqlState::from_bytes(state));
            assert_eq!(err.is_postgres_transaction_conflict(), expect_conflict);
            assert_eq!(err.is_unique_violation(), expect_unique);
            let rendered = format!("{err} | {err:?}");
            assert!(!rendered.contains("SENSITIVE_SQL_AND_PARAM_SECRET_VALUE"));
            assert!(!rendered.contains("stub:stub"));
        }
    }
}

#[cfg(feature = "mysql")]
mod mysql_tests {
    use std::time::Duration;

    use axutils_sql::{MySqlClient, SqlConfig, SqlError, SqlState};
    use axutils_testkit::sql::SqlWireStub;

    #[tokio::test]
    async fn mysql_client_rejects_mismatched_driver_scheme() {
        let cfg = SqlConfig::new("postgres://stub:stub@127.0.0.1:1/stub").unwrap();
        assert_eq!(
            MySqlClient::connect(cfg).await.unwrap_err(),
            SqlError::InvalidConfig { field: "driver" }
        );
    }

    #[tokio::test]
    async fn mysql_wire_stub_extracts_sqlstate_and_redacts_message() {
        for (code, state, expect_unique) in [
            (1062_u16, *b"23000", true),
            (1452_u16, *b"23000", false),
            (1213_u16, *b"40001", false),
        ] {
            let stub =
                SqlWireStub::start_mysql_error(code, state, "SENSITIVE_MYSQL_CREDENTIAL_MESSAGE");
            let cfg = SqlConfig::new(stub.mysql_url())
                .unwrap()
                .with_acquire_timeout(Duration::from_secs(2))
                .unwrap();
            let err = MySqlClient::connect(cfg).await.unwrap_err();
            assert_eq!(err.sql_state(), SqlState::from_bytes(state));
            assert_eq!(err.is_unique_violation(), expect_unique);
            let rendered = format!("{err} | {err:?}");
            assert!(!rendered.contains("SENSITIVE_MYSQL_CREDENTIAL_MESSAGE"));
            assert!(!rendered.contains("stub:stub"));
        }
    }
}

#[cfg(feature = "sqlite")]
mod sqlite_tests {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
        time::Duration,
    };

    use axutils_sql::{SqlConfig, SqlError, SqlTransportErrorKind, SqliteClient};
    use tokio::time;

    #[test]
    fn sqlite_connect_rejects_missing_runtime_before_io() {
        let mut fut = pin!(SqliteClient::connect(
            SqlConfig::new("sqlite::memory:").unwrap(),
        ));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(
            fut.as_mut().poll(&mut cx),
            Poll::Ready(Err(SqlError::RuntimeRequired))
        ));
    }

    #[tokio::test]
    async fn sqlite_client_crud_unique_violation_and_managed_transaction() {
        let cfg = SqlConfig::new("sqlite::memory:")
            .unwrap()
            .with_max_rows(2)
            .unwrap();
        let client = SqliteClient::connect(cfg).await.unwrap();
        assert_eq!(client.max_rows(), 2);
        assert!(format!("{client:?}").contains("sqlite"));

        client
            .execute(
                client.query("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL)"),
            )
            .await
            .unwrap();
        for (id, name) in [(1_i64, "one"), (2, "two"), (3, "three")] {
            client
                .execute(
                    client
                        .query("INSERT INTO items (id, name) VALUES (?, ?)")
                        .bind(id)
                        .bind(name),
                )
                .await
                .unwrap();
        }

        // 真实 SQLite 唯一约束冲突应被识别为 `is_unique_violation() == true` 且脱敏。
        let dup_err = client
            .execute(
                client
                    .query("INSERT INTO items (id, name) VALUES (?, ?)")
                    .bind(1_i64)
                    .bind("SECRET_DUP_NAME"),
            )
            .await
            .unwrap_err();
        assert!(dup_err.is_unique_violation(), "{dup_err:?}");
        assert!(!format!("{dup_err} | {dup_err:?}").contains("SECRET_DUP_NAME"));

        assert_eq!(
            client
                .fetch_scalar(client.query_scalar::<i64>("SELECT COUNT(*) FROM items"))
                .await
                .unwrap(),
            3
        );
        assert_eq!(
            client
                .fetch_one_as::<(i64, String)>(
                    client
                        .query_as("SELECT id, name FROM items WHERE id = ?")
                        .bind(1_i64)
                )
                .await
                .unwrap(),
            (1, "one".to_owned())
        );
        assert!(
            client
                .fetch_one(client.query("SELECT id FROM items WHERE id = 99"))
                .await
                .unwrap_err()
                == SqlError::RowNotFound
        );
        assert!(
            client
                .fetch_optional(client.query("SELECT id FROM items WHERE id = 99"))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            client
                .fetch_optional_as::<(i64,)>(client.query_as("SELECT id FROM items WHERE id = 99"))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            client
                .fetch_all_as::<(i64,)>(
                    client.query_as("SELECT id FROM items WHERE id <= 2 ORDER BY id")
                )
                .await
                .unwrap(),
            vec![(1,), (2,)]
        );
        assert_eq!(
            client
                .fetch_all(client.query("SELECT id FROM items ORDER BY id"))
                .await
                .unwrap_err(),
            SqlError::RowLimitExceeded { limit: 2 }
        );
        assert_eq!(
            client
                .fetch_all_as::<(i64,)>(client.query_as(
                    "SELECT value FROM (SELECT 1 AS pos, 1 AS value UNION ALL SELECT 2, 2 UNION ALL SELECT 3, 'bad') ORDER BY pos"
                ))
                .await
                .unwrap_err(),
            SqlError::Transport(SqlTransportErrorKind::Decode)
        );

        // 受管事务继承 `max_rows = 2` 并支持查询/提交/回滚/析构回滚。
        let mut tx = client.begin().await.unwrap();
        assert_eq!(tx.max_rows(), 2);
        assert!(format!("{tx:?}").contains("SqlTransaction"));
        assert_eq!(
            tx.fetch_all(tx.query("SELECT id FROM items ORDER BY id"))
                .await
                .unwrap_err(),
            SqlError::RowLimitExceeded { limit: 2 }
        );
        assert_eq!(
            tx.fetch_all_as::<(i64,)>(tx.query_as("SELECT id FROM items ORDER BY id"))
                .await
                .unwrap_err(),
            SqlError::RowLimitExceeded { limit: 2 }
        );
        assert_eq!(
            tx.fetch_scalar(tx.query_scalar::<i64>("SELECT COUNT(*) FROM items"))
                .await
                .unwrap(),
            3
        );
        assert_eq!(
            tx.fetch_one_as::<(i64,)>(tx.query_as("SELECT id FROM items WHERE id = 2"))
                .await
                .unwrap(),
            (2,)
        );
        assert!(
            tx.fetch_optional(tx.query("SELECT id FROM items WHERE id = 99"))
                .await
                .unwrap()
                .is_none()
        );
        tx.execute(tx.query("INSERT INTO items (id, name) VALUES (4, 'rb')"))
            .await
            .unwrap();
        tx.rollback().await.unwrap();

        let mut tx = client.begin().await.unwrap();
        assert_eq!(
            tx.fetch_optional_as::<(i64,)>(tx.query_as("SELECT id FROM items WHERE id = 2"))
                .await
                .unwrap(),
            Some((2,))
        );
        assert!(
            tx.fetch_optional_as::<(i64,)>(tx.query_as("SELECT id FROM items WHERE id = 99"))
                .await
                .unwrap()
                .is_none()
        );
        tx.execute(tx.query("INSERT INTO items (id, name) VALUES (4, 'cm')"))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            client
                .fetch_scalar(client.query_scalar::<i64>("SELECT COUNT(*) FROM items"))
                .await
                .unwrap(),
            4
        );

        {
            let mut dropped_tx = client.begin().await.unwrap();
            dropped_tx
                .execute(dropped_tx.query("INSERT INTO items (id, name) VALUES (5, 'drop')"))
                .await
                .unwrap();
        }
        assert_eq!(
            client
                .fetch_scalar(client.query_scalar::<i64>("SELECT COUNT(*) FROM items"))
                .await
                .unwrap(),
            4
        );

        assert!(!client.is_closed());
        client.close().await.unwrap();
        assert!(client.is_closed());
        assert_eq!(
            client.execute(client.query("SELECT 1")).await.unwrap_err(),
            SqlError::PoolClosed
        );
    }

    #[tokio::test]
    async fn sqlite_pool_acquire_timeout_and_cancel_release() {
        let client = SqliteClient::connect(
            SqlConfig::new("sqlite::memory:")
                .unwrap()
                .with_acquire_timeout(Duration::from_millis(80))
                .unwrap(),
        )
        .await
        .unwrap();
        let held = client.begin().await.unwrap();
        assert_eq!(
            client.execute(client.query("SELECT 1")).await.unwrap_err(),
            SqlError::PoolAcquireTimeout
        );
        held.rollback().await.unwrap();

        let client2 = SqliteClient::connect(
            SqlConfig::new("sqlite::memory:")
                .unwrap()
                .with_acquire_timeout(Duration::from_secs(5))
                .unwrap(),
        )
        .await
        .unwrap();
        let held2 = client2.begin().await.unwrap();
        let task = tokio::spawn({
            let c = client2.clone();
            async move { c.fetch_all(c.query("SELECT 1")).await }
        });
        time::sleep(Duration::from_millis(15)).await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        held2.rollback().await.unwrap();
        assert_eq!(
            client2
                .fetch_scalar(client2.query_scalar::<i64>("SELECT 42"))
                .await
                .unwrap(),
            42
        );
        client2.close().await.unwrap();
        client.close().await.unwrap();
    }

    #[tokio::test]
    async fn sqlite_rejects_mismatched_scheme() {
        let cfg = SqlConfig::new("postgres://stub:stub@127.0.0.1:1/stub").unwrap();
        assert_eq!(
            SqliteClient::connect(cfg).await.unwrap_err(),
            SqlError::InvalidConfig { field: "driver" }
        );
    }
}

#[cfg(all(feature = "any", feature = "sqlite"))]
#[tokio::test]
async fn any_sql_client_works_with_sqlite_memory() {
    use axutils_sql::{AnySqlClient, SqlConfig};

    let client = AnySqlClient::connect(SqlConfig::new("sqlite::memory:").unwrap())
        .await
        .unwrap();
    assert_eq!(
        client
            .fetch_scalar(client.query_scalar::<i64>("SELECT 7"))
            .await
            .unwrap(),
        7
    );
    client.close().await.unwrap();
}

#[cfg(all(feature = "global", feature = "sqlite"))]
#[tokio::test]
async fn global_sqlite_supports_init_scoped_replace_and_take() {
    use axutils_sql::{GlobalError, SqlConfig, SqliteClient, global_sqlite};

    let cell = global_sqlite();
    let _ = cell.take();
    assert!(matches!(cell.get(), Err(GlobalError::NotInitialized)));

    let c1 = SqliteClient::connect(SqlConfig::new("sqlite::memory:").unwrap())
        .await
        .unwrap();
    let c2 = SqliteClient::connect(SqlConfig::new("sqlite::memory:").unwrap())
        .await
        .unwrap();
    cell.init(c1.clone()).unwrap();
    assert!(matches!(
        cell.init(c2.clone()),
        Err(GlobalError::AlreadyInitialized)
    ));

    c1.execute(c1.query("CREATE TABLE tag (v INTEGER); INSERT INTO tag VALUES (1);"))
        .await
        .unwrap();
    c2.execute(c2.query("CREATE TABLE tag (v INTEGER); INSERT INTO tag VALUES (2);"))
        .await
        .unwrap();

    let scoped_val = cell
        .with_scoped_async(c2.clone(), async {
            let cur = cell.get().unwrap();
            cur.fetch_scalar(cur.query_scalar::<i64>("SELECT v FROM tag"))
                .await
                .unwrap()
        })
        .await;
    assert_eq!(scoped_val, 2);

    let global_val = cell
        .get()
        .unwrap()
        .fetch_scalar(cell.get().unwrap().query_scalar::<i64>("SELECT v FROM tag"))
        .await
        .unwrap();
    assert_eq!(global_val, 1);

    let old = cell.replace(c2).unwrap();
    old.close().await.unwrap();
    let taken = cell.take().unwrap();
    taken.close().await.unwrap();
}

#[cfg(feature = "sqlite")]
mod tracing_capture {
    use std::{
        future::Future,
        io::Write,
        sync::{Arc, Mutex as StdMutex, OnceLock, PoisonError},
    };

    use tokio::sync::Mutex as AsyncMutex;
    use tracing::{Level, subscriber};
    use tracing_subscriber::fmt::writer::MakeWriter;

    #[derive(Clone)]
    struct Capture(Arc<StdMutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Capture {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    struct GlobalHarness {
        buffer: Arc<StdMutex<Vec<u8>>>,
        lock: AsyncMutex<()>,
    }

    static HARNESS: OnceLock<GlobalHarness> = OnceLock::new();

    /// 在整个测试二进制内仅安装一次全局 TRACE 订阅者并串行隔离单次捕获，
    /// 同时兼容单进程 `cargo test` 与多进程 `cargo nextest`，并覆盖 SQLx 工作线程事件。
    pub(super) async fn capture_logs<F, Fut>(action: F) -> String
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = ()>,
    {
        let harness = HARNESS.get_or_init(|| {
            let buffer = Arc::new(StdMutex::new(Vec::new()));
            let dispatch = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_max_level(Level::TRACE)
                .with_writer(Capture(Arc::clone(&buffer)))
                .finish();
            subscriber::set_global_default(dispatch).expect("set global tracing subscriber");
            GlobalHarness {
                buffer,
                lock: AsyncMutex::new(()),
            }
        });
        let _guard = harness.lock.lock().await;
        harness
            .buffer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        action().await;
        let bytes = harness
            .buffer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        String::from_utf8(bytes).unwrap()
    }
}

#[cfg(all(feature = "tracing", feature = "sqlite"))]
#[tokio::test]
async fn tracing_events_redact_sql_literals() {
    use axutils_sql::{SqlConfig, SqliteClient};

    let output = tracing_capture::capture_logs(|| async {
        let client = SqliteClient::connect(SqlConfig::new("sqlite::memory:").unwrap())
            .await
            .unwrap();
        let value = client
            .fetch_scalar(client.query_scalar::<String>("SELECT 'AXUTILS_SQL_LITERAL_SECRET'"))
            .await
            .unwrap();
        assert_eq!(value, "AXUTILS_SQL_LITERAL_SECRET");
        let _ = client.fetch_one(client.query("SELECT 1 WHERE 0")).await;
        client.close().await.unwrap();
    })
    .await;

    assert!(
        output.contains("axutils::sql"),
        "未捕获到观测事件: {output}"
    );
    assert!(
        !output.contains("AXUTILS_SQL_LITERAL_SECRET"),
        "默认关闭语句日志时 SQL 字面量不应泄漏: {output}"
    );
    assert!(
        !output.contains("sqlx::query"),
        "默认关闭语句日志时不应输出 sqlx::query 事件: {output}"
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn configurable_statement_logging_emits_regular_and_slow_sqlx_events() {
    use axutils_sql::{SqlConfig, SqlStatementLogLevel, SqliteClient};

    // 1. 显式开启普通语句日志（无需开启 axutils-sql/tracing feature 即可由 SQLx 直接发射）；
    //    即使同时显式设置 `slow == Off` 且阈值为 0，长耗时查询也应按普通级别记录且不误标 slow。
    let regular_output = tracing_capture::capture_logs(|| async {
        let cfg = SqlConfig::new("sqlite::memory:")
            .unwrap()
            .with_statement_log_level(SqlStatementLogLevel::Info)
            .with_slow_statement_logging(SqlStatementLogLevel::Off, Duration::ZERO)
            .unwrap();
        let client = SqliteClient::connect(cfg).await.unwrap();
        let value = client
            .fetch_scalar(client.query_scalar::<String>("SELECT 'AXUTILS_SQL_REGULAR_LOG_TOKEN'"))
            .await
            .unwrap();
        assert_eq!(value, "AXUTILS_SQL_REGULAR_LOG_TOKEN");
        client.close().await.unwrap();
    })
    .await;
    assert!(
        regular_output.lines().any(|line| {
            line.contains("INFO")
                && line.contains("sqlx::query")
                && line.contains("AXUTILS_SQL_REGULAR_LOG_TOKEN")
                && !line.contains("slow statement")
        }),
        "普通语句日志未按单行 INFO sqlx::query 正常输出: {regular_output}"
    );

    // 2. 仅开启慢语句日志（阈值 0 确定性命中），普通语句保持 Off。
    let slow_output = tracing_capture::capture_logs(|| async {
        let cfg = SqlConfig::new("sqlite::memory:")
            .unwrap()
            .with_slow_statement_logging(SqlStatementLogLevel::Warn, Duration::ZERO)
            .unwrap();
        let client = SqliteClient::connect(cfg).await.unwrap();
        let value = client
            .fetch_scalar(client.query_scalar::<String>("SELECT 'AXUTILS_SQL_SLOW_LOG_TOKEN'"))
            .await
            .unwrap();
        assert_eq!(value, "AXUTILS_SQL_SLOW_LOG_TOKEN");
        client.close().await.unwrap();
    })
    .await;
    assert!(
        slow_output.lines().any(|line| {
            line.contains("WARN")
                && line.contains("sqlx::query")
                && line.contains("slow statement")
                && line.contains("AXUTILS_SQL_SLOW_LOG_TOKEN")
        }),
        "慢查询日志未按单行 WARN sqlx::query slow statement 输出: {slow_output}"
    );

    // 3. 慢查询阈值较高且普通语句保持 Off 时，不应输出该语句。
    let quiet_output = tracing_capture::capture_logs(|| async {
        let cfg = SqlConfig::new("sqlite::memory:")
            .unwrap()
            .with_slow_statement_logging(SqlStatementLogLevel::Warn, Duration::from_secs(60))
            .unwrap();
        let client = SqliteClient::connect(cfg).await.unwrap();
        let value = client
            .fetch_scalar(
                client.query_scalar::<String>("SELECT 'AXUTILS_SQL_BELOW_THRESHOLD_TOKEN'"),
            )
            .await
            .unwrap();
        assert_eq!(value, "AXUTILS_SQL_BELOW_THRESHOLD_TOKEN");
        client.close().await.unwrap();
    })
    .await;
    assert!(
        !quiet_output.contains("AXUTILS_SQL_BELOW_THRESHOLD_TOKEN"),
        "未达慢查询阈值的语句不应输出: {quiet_output}"
    );
}

#[cfg(all(feature = "any", feature = "sqlite"))]
#[tokio::test]
async fn any_sql_client_forwards_statement_logging_config() {
    use axutils_sql::{AnySqlClient, SqlConfig, SqlStatementLogLevel};

    let output = tracing_capture::capture_logs(|| async {
        let cfg = SqlConfig::new("sqlite::memory:")
            .unwrap()
            .with_statement_log_level(SqlStatementLogLevel::Debug);
        let client = AnySqlClient::connect(cfg).await.unwrap();
        let value = client
            .fetch_scalar(client.query_scalar::<String>("SELECT 'AXUTILS_SQL_ANY_LOG_TOKEN'"))
            .await
            .unwrap();
        assert_eq!(value, "AXUTILS_SQL_ANY_LOG_TOKEN");
        client.close().await.unwrap();
    })
    .await;
    assert!(
        output.lines().any(|line| {
            line.contains("DEBUG")
                && line.contains("sqlx::query")
                && line.contains("AXUTILS_SQL_ANY_LOG_TOKEN")
        }),
        "AnySqlClient 未透传语句日志配置: {output}"
    );
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "需要启动真实 PostgreSQL 17 服务（cargo xtask live-env up postgres）"]
async fn live_postgres_transaction_conflict_closed_loop() {
    use std::time::Duration;

    use axutils_core::error::ErrorMeta;
    use axutils_sql::{PgClient, SqlConfig, SqlState};

    let url = std::env::var("AXUTILS_LIVE_POSTGRES_URL").unwrap_or_else(|_| {
        "postgres://axutils:axutils_test_password@127.0.0.1:5432/axutils_test?sslmode=disable"
            .to_owned()
    });
    let cfg = SqlConfig::new(url)
        .unwrap()
        .with_max_connections(4)
        .unwrap()
        .with_acquire_timeout(Duration::from_secs(5))
        .unwrap();
    let client = PgClient::connect(cfg).await.unwrap();

    client
        .execute(client.query("DROP TABLE IF EXISTS axutils_live_pg_conflict"))
        .await
        .unwrap();
    client
        .execute(
            client.query(
                "CREATE TABLE axutils_live_pg_conflict (id INT PRIMARY KEY, val INT NOT NULL)",
            ),
        )
        .await
        .unwrap();

    // 基础 CRUD 与受管事务闭环校验。
    client
        .execute(
            client
                .query("INSERT INTO axutils_live_pg_conflict (id, val) VALUES ($1, $2), ($3, $4)")
                .bind(1_i32)
                .bind(10_i32)
                .bind(2_i32)
                .bind(20_i32),
        )
        .await
        .unwrap();
    let row: (i32, i32) = client
        .fetch_one_as(
            client
                .query_as("SELECT id, val FROM axutils_live_pg_conflict WHERE id = $1")
                .bind(1_i32),
        )
        .await
        .unwrap();
    assert_eq!(row, (1, 10));
    assert_eq!(
        client
            .fetch_optional_as::<(i32,)>(
                client.query_as("SELECT val FROM axutils_live_pg_conflict WHERE id = 999")
            )
            .await
            .unwrap(),
        None
    );

    // 真实唯一约束违例（SQLSTATE 23505）与脱敏红线。
    let dup_err = client
        .execute(
            client
                .query("INSERT INTO axutils_live_pg_conflict (id, val) VALUES ($1, $2)")
                .bind(1_i32)
                .bind(999_i32),
        )
        .await
        .unwrap_err();
    assert!(dup_err.is_unique_violation(), "{dup_err:?}");
    assert_eq!(dup_err.sql_state(), SqlState::from_code("23505"));
    assert!(!format!("{dup_err} | {dup_err:?}").contains("axutils_test_password"));

    // 双 SERIALIZABLE 事务交叉读写（write skew）确定性触发真实 PostgreSQL 40001。
    let mut tx1 = client.begin().await.unwrap();
    let mut tx2 = client.begin().await.unwrap();
    tx1.execute(tx1.query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE"))
        .await
        .unwrap();
    tx2.execute(tx2.query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE"))
        .await
        .unwrap();

    let v1: i32 = tx1
        .fetch_scalar(tx1.query_scalar("SELECT val FROM axutils_live_pg_conflict WHERE id = 1"))
        .await
        .unwrap();
    let v2: i32 = tx2
        .fetch_scalar(tx2.query_scalar("SELECT val FROM axutils_live_pg_conflict WHERE id = 2"))
        .await
        .unwrap();
    tx1.execute(
        tx1.query("UPDATE axutils_live_pg_conflict SET val = $1 WHERE id = 2")
            .bind(v1 + 1),
    )
    .await
    .unwrap();
    tx2.execute(
        tx2.query("UPDATE axutils_live_pg_conflict SET val = $1 WHERE id = 1")
            .bind(v2 + 1),
    )
    .await
    .unwrap();

    tx1.commit().await.unwrap();
    let conflict_err = tx2.commit().await.unwrap_err();
    assert!(
        conflict_err.is_postgres_transaction_conflict(),
        "{conflict_err:?}"
    );
    assert!(matches!(
        conflict_err.sql_state().map(|s| s.as_bytes()),
        Some([b'4', b'0', b'0', b'0', b'1'] | [b'4', b'0', b'P', b'0', b'1'])
    ));
    assert!(conflict_err.is_retryable());
    let rendered = format!("{conflict_err} | {conflict_err:?}");
    assert!(!rendered.contains("axutils_live_pg_conflict"));
    assert!(!rendered.contains("axutils_test_password"));

    client
        .execute(client.query("DROP TABLE IF EXISTS axutils_live_pg_conflict"))
        .await
        .unwrap();
    client.close().await.unwrap();
}

#[cfg(feature = "mysql")]
#[tokio::test]
#[ignore = "需要启动真实 MySQL 8.4 服务（cargo xtask live-env up mysql）"]
async fn live_mysql_crud_and_unique_violation() {
    use std::time::Duration;

    use axutils_sql::{MySqlClient, SqlConfig, SqlState};

    let url = std::env::var("AXUTILS_LIVE_MYSQL_URL").unwrap_or_else(|_| {
        "mysql://axutils:axutils_test_password@127.0.0.1:3306/axutils_test?ssl-mode=disabled"
            .to_owned()
    });
    let cfg = SqlConfig::new(url)
        .unwrap()
        .with_max_connections(4)
        .unwrap()
        .with_acquire_timeout(Duration::from_secs(5))
        .unwrap();
    let client = MySqlClient::connect(cfg).await.unwrap();

    client
        .execute(client.query("DROP TABLE IF EXISTS axutils_live_my_child"))
        .await
        .unwrap();
    client
        .execute(client.query("DROP TABLE IF EXISTS axutils_live_my_parent"))
        .await
        .unwrap();
    client
        .execute(client.query(
            "CREATE TABLE axutils_live_my_parent (id INT PRIMARY KEY, name VARCHAR(64) NOT NULL)",
        ))
        .await
        .unwrap();
    client
        .execute(client.query(
            "CREATE TABLE axutils_live_my_child (id INT PRIMARY KEY, parent_id INT NOT NULL, FOREIGN KEY (parent_id) REFERENCES axutils_live_my_parent(id))",
        ))
        .await
        .unwrap();

    // 基础 CRUD 与受管事务闭环校验。
    let mut tx = client.begin().await.unwrap();
    tx.execute(
        tx.query("INSERT INTO axutils_live_my_parent (id, name) VALUES (?, ?)")
            .bind(1_i32)
            .bind("alice"),
    )
    .await
    .unwrap();
    assert_eq!(
        tx.fetch_optional_as::<(String,)>(
            tx.query_as("SELECT name FROM axutils_live_my_parent WHERE id = ?")
                .bind(1_i32)
        )
        .await
        .unwrap(),
        Some(("alice".to_owned(),))
    );
    tx.commit().await.unwrap();

    let count: i64 = client
        .fetch_scalar(client.query_scalar("SELECT COUNT(*) FROM axutils_live_my_parent"))
        .await
        .unwrap();
    assert_eq!(count, 1);

    // 真实 MySQL 唯一约束违例（1062 / 23000）应精准命中 is_unique_violation()。
    let dup_err = client
        .execute(
            client
                .query("INSERT INTO axutils_live_my_parent (id, name) VALUES (?, ?)")
                .bind(1_i32)
                .bind("SECRET_MYSQL_DUP"),
        )
        .await
        .unwrap_err();
    assert!(dup_err.is_unique_violation(), "{dup_err:?}");
    assert_eq!(dup_err.sql_state(), SqlState::from_code("23000"));
    let dup_text = format!("{dup_err} | {dup_err:?}");
    assert!(!dup_text.contains("SECRET_MYSQL_DUP"));
    assert!(!dup_text.contains("axutils_test_password"));

    // 真实 MySQL 外键违例（1452 / 23000）不应被误判为唯一约束冲突。
    let fk_err = client
        .execute(
            client
                .query("INSERT INTO axutils_live_my_child (id, parent_id) VALUES (?, ?)")
                .bind(1_i32)
                .bind(999_999_i32),
        )
        .await
        .unwrap_err();
    assert_eq!(fk_err.sql_state(), SqlState::from_code("23000"));
    assert!(!fk_err.is_unique_violation(), "{fk_err:?}");

    client
        .execute(client.query("DROP TABLE IF EXISTS axutils_live_my_child"))
        .await
        .unwrap();
    client
        .execute(client.query("DROP TABLE IF EXISTS axutils_live_my_parent"))
        .await
        .unwrap();
    client.close().await.unwrap();
}

mod public_sqlx_classification_tests {
    use std::{borrow::Cow, error::Error as _, fmt, io};

    use axutils_core::error::{ErrorCategory, ErrorMeta};
    use axutils_sql::{SqlError, SqlState, SqlTransportErrorKind, is_unique_violation};
    use sqlx::error::{DatabaseError, ErrorKind};

    #[derive(Debug)]
    struct FakeDbError {
        code: Option<String>,
        kind: ErrorKind,
        secret_message: &'static str,
    }

    impl fmt::Display for FakeDbError {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str(self.secret_message)
        }
    }

    impl std::error::Error for FakeDbError {}

    impl DatabaseError for FakeDbError {
        fn message(&self) -> &str {
            self.secret_message
        }

        fn code(&self) -> Option<Cow<'_, str>> {
            self.code.as_deref().map(Cow::Borrowed)
        }

        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> ErrorKind {
            match self.kind {
                ErrorKind::UniqueViolation => ErrorKind::UniqueViolation,
                ErrorKind::ForeignKeyViolation => ErrorKind::ForeignKeyViolation,
                ErrorKind::NotNullViolation => ErrorKind::NotNullViolation,
                ErrorKind::CheckViolation => ErrorKind::CheckViolation,
                _ => ErrorKind::Other,
            }
        }
    }

    fn db_error(code: Option<&str>, kind: ErrorKind) -> sqlx::Error {
        sqlx::Error::Database(Box::new(FakeDbError {
            code: code.map(str::to_owned),
            kind,
            secret_message: "SENSITIVE_SQL_DETAIL: password=topsecret",
        }))
    }

    #[test]
    fn from_sqlx_maps_variants_and_redacts_all_details() {
        let row_not_found = sqlx::Error::RowNotFound;
        assert_eq!(SqlError::from_sqlx(&row_not_found), SqlError::RowNotFound);
        assert_eq!(SqlError::from(&row_not_found), SqlError::RowNotFound);
        assert_eq!(
            SqlError::from_sqlx(&row_not_found).error_code(),
            "sql_row_not_found"
        );

        let pool_timeout = sqlx::Error::PoolTimedOut;
        assert_eq!(
            SqlError::from_sqlx(&pool_timeout),
            SqlError::PoolAcquireTimeout
        );
        assert_eq!(
            SqlError::from_sqlx(&pool_timeout).error_code(),
            "sql_pool_acquire_timeout"
        );

        let pool_closed = sqlx::Error::PoolClosed;
        assert_eq!(SqlError::from_sqlx(&pool_closed), SqlError::PoolClosed);

        let col_not_found = sqlx::Error::ColumnNotFound("secret_col".to_owned());
        let mapped_col = SqlError::from_sqlx(&col_not_found);
        assert_eq!(
            mapped_col,
            SqlError::Transport(SqlTransportErrorKind::Column)
        );
        assert_eq!(mapped_col.category(), ErrorCategory::Codec);
        assert_eq!(mapped_col.error_code(), "sql_transport_column");
        assert!(!format!("{mapped_col} {mapped_col:?}").contains("secret_col"));

        let col_decode = sqlx::Error::ColumnDecode {
            index: "secret_idx".to_owned(),
            source: Box::new(io::Error::other("secret_decode_err")),
        };
        let mapped_decode = SqlError::from_sqlx(&col_decode);
        assert_eq!(
            mapped_decode,
            SqlError::Transport(SqlTransportErrorKind::Decode)
        );
        assert_eq!(mapped_decode.error_code(), "sql_transport_decode");
        assert!(!format!("{mapped_decode} {mapped_decode:?}").contains("secret_decode_err"));

        let crashed = sqlx::Error::WorkerCrashed;
        let mapped_crashed = SqlError::from_sqlx(&crashed);
        assert_eq!(
            mapped_crashed,
            SqlError::Transport(SqlTransportErrorKind::WorkerCrashed)
        );
        assert_eq!(mapped_crashed.category(), ErrorCategory::Unavailable);
        assert_eq!(mapped_crashed.error_code(), "sql_transport_worker_crashed");
        assert!(mapped_crashed.is_infrastructure_unavailable());
        assert!(!mapped_crashed.is_retryable());
        assert!(mapped_crashed.source().is_none());

        let io_timeout = sqlx::Error::Io(io::Error::new(io::ErrorKind::TimedOut, "secret_host"));
        assert_eq!(
            SqlError::from_sqlx(&io_timeout),
            SqlError::Transport(SqlTransportErrorKind::Timeout)
        );
    }

    #[test]
    fn sql_state_and_unique_violation_distinguish_codes_and_redact() {
        let pg_unique = db_error(Some("23505"), ErrorKind::UniqueViolation);
        assert_eq!(
            SqlState::from_sqlx(&pg_unique),
            SqlState::from_code("23505")
        );
        assert!(is_unique_violation(&pg_unique));
        let mapped_unique = SqlError::from_sqlx(&pg_unique);
        assert_eq!(mapped_unique.error_code(), "sql_unique_violation");
        assert!(mapped_unique.source().is_none());
        let text = format!("{mapped_unique} {mapped_unique:?}");
        assert!(!text.contains("SENSITIVE_SQL_DETAIL"));
        assert!(!text.contains("topsecret"));

        // 非唯一冲突（23000 外键、23503 外键、40001 序列化冲突）不得误判为 unique violation。
        let fk_23000 = db_error(Some("23000"), ErrorKind::ForeignKeyViolation);
        assert_eq!(SqlState::from_sqlx(&fk_23000), SqlState::from_code("23000"));
        assert!(!is_unique_violation(&fk_23000));

        let fk_23503 = db_error(Some("23503"), ErrorKind::ForeignKeyViolation);
        assert!(!is_unique_violation(&fk_23503));

        let conflict_40001 = db_error(Some("40001"), ErrorKind::Other);
        assert!(!is_unique_violation(&conflict_40001));
        assert!(SqlError::from_sqlx(&conflict_40001).is_postgres_transaction_conflict());

        // 非法或缺失 5 字节 ASCII SQLSTATE 应过滤为 None。
        let bad_len = db_error(Some("1234"), ErrorKind::Other);
        assert_eq!(SqlState::from_sqlx(&bad_len), None);
        let non_ascii = db_error(Some("2350é"), ErrorKind::Other);
        assert_eq!(SqlState::from_sqlx(&non_ascii), None);
        assert_eq!(SqlState::from_sqlx(&sqlx::Error::RowNotFound), None);
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn v410_sqlite_scalar_helpers_ping_pool_stats_and_with_transaction() {
    use axutils_sql::{SqlConfig, SqlError, SqliteClient};

    let client = SqliteClient::connect(
        SqlConfig::new("sqlite::memory:")
            .unwrap()
            .with_max_rows(2)
            .unwrap(),
    )
    .await
    .unwrap();

    // ping 与连接池水位观测。
    client.ping().await.unwrap();
    assert!(client.pool_size() >= 1);
    assert!(client.num_idle() <= client.pool_size() as usize);

    client
        .execute(client.query("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL)"))
        .await
        .unwrap();

    // with_transaction 成功自动提交。
    let inserted: i64 = client
        .with_transaction(async |tx| {
            tx.execute(tx.query("INSERT INTO items (id, name) VALUES (1, 'a'), (2, 'b')"))
                .await?;
            let opt: Option<String> = tx
                .fetch_scalar_optional(tx.query_scalar("SELECT name FROM items WHERE id = 1"))
                .await?;
            assert_eq!(opt.as_deref(), Some("a"));
            assert_eq!(
                tx.fetch_scalar_optional::<String>(
                    tx.query_scalar("SELECT name FROM items WHERE id = 999")
                )
                .await?,
                None
            );
            let names: Vec<String> = tx
                .fetch_all_scalar(tx.query_scalar("SELECT name FROM items ORDER BY id"))
                .await?;
            assert_eq!(names, vec!["a".to_owned(), "b".to_owned()]);
            Ok::<_, SqlError>(2)
        })
        .await
        .unwrap();
    assert_eq!(inserted, 2);

    // with_transaction 返回 Err 时自动回滚。
    #[derive(Debug, PartialEq)]
    enum AppErr {
        Sql(SqlError),
        BusinessAbort,
    }
    impl From<SqlError> for AppErr {
        fn from(e: SqlError) -> Self {
            Self::Sql(e)
        }
    }
    let aborted: Result<(), AppErr> = client
        .with_transaction(async |tx| {
            tx.execute(tx.query("INSERT INTO items (id, name) VALUES (3, 'rolled_back')"))
                .await?;
            Err(AppErr::BusinessAbort)
        })
        .await;
    assert_eq!(aborted, Err(AppErr::BusinessAbort));
    assert_eq!(
        client
            .fetch_scalar_optional::<String>(
                client.query_scalar("SELECT name FROM items WHERE id = 3")
            )
            .await
            .unwrap(),
        None
    );

    // 客户端级 fetch_all_scalar 遵守 max_rows 上限。
    assert_eq!(
        client
            .fetch_all_scalar::<i64>(client.query_scalar("SELECT id FROM items ORDER BY id"))
            .await
            .unwrap(),
        vec![1, 2]
    );
    client
        .execute(client.query("INSERT INTO items (id, name) VALUES (3, 'c')"))
        .await
        .unwrap();
    assert_eq!(
        client
            .fetch_all_scalar::<i64>(client.query_scalar("SELECT id FROM items ORDER BY id"))
            .await
            .unwrap_err(),
        SqlError::RowLimitExceeded { limit: 2 }
    );

    client.close().await.unwrap();
}
