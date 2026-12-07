#![cfg(feature = "tracing")]

use std::io::Write;
#[cfg(feature = "http")]
use std::io::{ErrorKind, Read};
#[cfg(feature = "http")]
use std::net::{TcpListener, TcpStream};
#[cfg(feature = "config")]
use std::path::PathBuf;
#[cfg(feature = "http")]
use std::sync::mpsc::{self, TryRecvError};
use std::sync::{Arc, Mutex};
#[cfg(feature = "http")]
use std::thread;
#[cfg(any(feature = "http", feature = "sqlx", feature = "sqlx-sqlite"))]
use std::time::Duration;
#[cfg(feature = "http")]
use std::time::Instant;

#[cfg(feature = "config")]
use axutils::config::{ConfigFormat, ConfigLoader};
#[cfg(feature = "http")]
use axutils::http::{
    HttpClient, HttpConfig, HttpError, HttpMethod, HttpRequest, HttpTransportErrorKind, RetryPolicy,
};
#[cfg(any(feature = "sqlx", feature = "sqlx-sqlite"))]
use axutils::sqlx::{SqlxClient, SqlxConfig, SqlxError};
#[cfg(any(
    feature = "config-async",
    feature = "http-async",
    feature = "sqlx",
    feature = "sqlx-sqlite"
))]
use tokio::runtime::Builder as RuntimeBuilder;
use tracing::{Level, subscriber};
use tracing_subscriber::fmt::writer::MakeWriter;

#[cfg(feature = "http")]
const HTTP_SENTINEL: &str = "AXUTILS_HTTP_URL_SECRET";
#[cfg(feature = "http")]
const HTTP_HEADER_SENTINEL: &str = "AXUTILS_HTTP_HEADER_SECRET";
#[cfg(feature = "http")]
const HTTP_BODY_SENTINEL: &str = "AXUTILS_HTTP_BODY_SECRET";
#[cfg(any(feature = "sqlx", feature = "sqlx-sqlite"))]
const SQL_SENTINEL: &str = "AXUTILS_SQL_BIND_SECRET";
#[cfg(any(feature = "sqlx", feature = "sqlx-sqlite"))]
const SQL_TEXT_SENTINEL: &str = "AXUTILS_SQL_TEXT_SECRET";
#[cfg(feature = "config")]
const CONFIG_SENTINEL: &str = "AXUTILS_CONFIG_PATH_SECRET";

#[derive(Clone)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("capture lock")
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

#[test]
fn tracing_minimal_feature_exercises_the_capture_harness() {
    let capture = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(true)
        .with_max_level(Level::DEBUG)
        .with_writer(Capture(Arc::clone(&capture)))
        .finish();

    subscriber::with_default(subscriber, || {
        tracing::debug!(
            target: "axutils::observability_test",
            operation = "capture_harness",
            mode = "scoped",
            outcome = "success",
        );
    });

    let output = captured(&capture);
    assert_event_count(
        &output,
        "axutils::observability_test",
        "capture_harness",
        Some("scoped"),
        "success",
        1,
    );
    assert!(!output.contains('\u{1b}'));
}

#[cfg(feature = "redis-invalidation")]
#[test]
fn redis_invalidation_diagnostics_classify_failures_without_exposing_keys() {
    use axutils::redis::{
        RedisClient, RedisConfig, RedisError, RedisInvalidationConfig, RedisInvalidationQueue,
    };
    use std::time::Duration;
    use tokio::{runtime::Builder, task};

    // 复用可观测性 target 隔离 subscriber 与并发队列状态测试的首次 callsite 注册。
    let capture = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_writer(Capture(Arc::clone(&capture)))
        .finish();
    subscriber::with_default(subscriber, || {
        let client = RedisClient::new(
            RedisConfig::single("redis://127.0.0.1:6379/0")
                .unwrap()
                .with_max_key_bytes(1)
                .unwrap(),
        )
        .unwrap();
        let queue = RedisInvalidationQueue::new(
            client,
            RedisInvalidationConfig {
                capacity: 1,
                batch_items: 2,
                batch_bytes: 64,
                io_timeout: Duration::from_secs(1),
                retry_delays: Vec::new(),
            },
        )
        .unwrap();
        let report = queue.enqueue(["SENSITIVE_KEY", "REJECTED_KEY"].map(String::from));
        assert_eq!(report.accepted, 1);
        assert_eq!(report.rejected, 1);
        assert_eq!(report.worker_error, Some(RedisError::RuntimeRequired));
        Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                assert_eq!(queue.enqueue([]).worker_error, None);
                task::yield_now().await;
                assert!(captured(&capture).contains("retry_exhausted"));
                drop(queue);
                task::yield_now().await;
            });
    });
    let output = captured(&capture);
    for event in [
        "cache_invalidation",
        "queue_full",
        "runtime_unavailable",
        "delete_failed",
        "invalid_key",
        "retry_exhausted",
        "worker_stopped",
    ] {
        assert!(output.contains(event), "缺少事件 {event}: {output}");
    }
    for secret in ["SENSITIVE_KEY", "REJECTED_KEY", "redis://", "127.0.0.1"] {
        assert!(!output.contains(secret), "诊断泄漏 {secret}");
    }
}

#[test]
#[cfg(feature = "http")]
fn captures_sync_http_events_without_sensitive_context() {
    let (url, server) = spawn_http_server();
    let capture = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(true)
        .with_max_level(Level::DEBUG)
        .with_writer(Capture(Arc::clone(&capture)))
        .finish();

    subscriber::with_default(subscriber, || {
        let client = HttpClient::new(HttpConfig::default()).expect("HTTP client");
        let request = HttpRequest::new(HttpMethod::Get, format!("{url}/{HTTP_SENTINEL}"))
            .expect("HTTP request")
            .with_header("x-axutils-secret", HTTP_HEADER_SENTINEL)
            .expect("HTTP request header")
            .with_body(HTTP_BODY_SENTINEL.as_bytes())
            .expect("HTTP request body");
        let response = client.execute(request).expect("loopback HTTP response");
        assert_eq!(response.status(), 200);
    });

    server.join().expect("HTTP server");
    let output = captured(&capture);
    assert!(
        output.contains("axutils::http"),
        "captured output:\n{output}"
    );
    assert!(
        output.contains("request_complete"),
        "captured output:\n{output}"
    );
    assert_event_count(
        &output,
        "axutils::http",
        "request_complete",
        Some("sync"),
        "success",
        1,
    );
    assert_dispatch_count(&output, "sync", 1);
    assert!(!output.contains(HTTP_SENTINEL));
    assert!(!output.contains(HTTP_HEADER_SENTINEL));
    assert!(!output.contains(HTTP_BODY_SENTINEL));
    assert!(!output.contains('\u{1b}'));
}

#[test]
#[cfg(feature = "config")]
fn captures_sync_config_events_without_sensitive_context() {
    let capture = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(true)
        .with_max_level(Level::DEBUG)
        .with_writer(Capture(Arc::clone(&capture)))
        .finish();
    let config_path = unique_config_path("sync");
    std::fs::write(&config_path, format!(r#"{{"value":"{CONFIG_SENTINEL}"}}"#))
        .expect("write config");

    subscriber::with_default(subscriber, || {
        let value = ConfigLoader::new()
            .load_value(&config_path)
            .expect("config value");
        assert_eq!(
            value.get("value").and_then(|value| value.as_str()),
            Some(CONFIG_SENTINEL)
        );
        assert!(
            ConfigLoader::new()
                .parse_value("{", ConfigFormat::Json)
                .is_err()
        );
        assert!(
            ConfigLoader::new()
                .parse::<u16>(
                    "PORT=\"${AXUTILS_LOG_OBSERVABILITY_MISSING_VARIABLE}\"",
                    ConfigFormat::Env,
                )
                .is_err()
        );
        let missing_path = unique_config_path("missing");
        let _ = std::fs::remove_file(&missing_path);
        assert!(ConfigLoader::new().load_value(missing_path).is_err());
    });

    let _ = std::fs::remove_file(&config_path);
    let output = captured(&capture);
    assert!(
        output.contains("axutils::config"),
        "captured output:\n{output}"
    );
    assert!(
        output.contains("operation=\"read\"") || output.contains("operation = \"read\""),
        "captured output:\n{output}"
    );
    assert!(
        output.contains("operation=\"parse\"") || output.contains("operation = \"parse\""),
        "captured output:\n{output}"
    );
    assert!(output.contains("error_kind=\"parse\"") || output.contains("error_kind = \"parse\""));
    assert!(
        output.contains("error_kind=\"undefined_variable\"")
            || output.contains("error_kind = \"undefined_variable\""),
        "captured output:\n{output}"
    );
    assert!(output.contains("error_kind=\"io\"") || output.contains("error_kind = \"io\""));
    assert_event_count(
        &output,
        "axutils::config",
        "read",
        Some("sync"),
        "success",
        1,
    );
    assert_event_count(&output, "axutils::config", "read", Some("sync"), "error", 1);
    assert_event_count(&output, "axutils::config", "parse", None, "success", 1);
    assert_event_count(&output, "axutils::config", "parse", None, "error", 2);
    assert!(!output.contains(CONFIG_SENTINEL));
    assert!(!output.contains('\u{1b}'));
}

#[test]
#[cfg(feature = "config")]
fn info_filter_hides_success_events_but_keeps_failures() {
    let capture = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(true)
        .with_max_level(Level::INFO)
        .with_writer(Capture(Arc::clone(&capture)))
        .finish();

    subscriber::with_default(subscriber, || {
        ConfigLoader::new()
            .parse_value("{}", ConfigFormat::Json)
            .expect("valid JSON");
        assert!(
            ConfigLoader::new()
                .parse_value("{", ConfigFormat::Json)
                .is_err()
        );
    });

    let output = captured(&capture);
    assert_event_count(&output, "axutils::config", "parse", None, "error", 1);
    assert_event_count(&output, "axutils::config", "parse", None, "success", 0);
    assert!(output.contains("outcome=\"error\"") || output.contains("outcome = \"error\""));
    assert!(!output.contains("outcome=\"success\""));
}

#[test]
#[cfg(feature = "http-async")]
fn captures_async_http_events_without_sensitive_context() {
    let (url, server) = spawn_http_server();
    let capture = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(true)
        .with_max_level(Level::DEBUG)
        .with_writer(Capture(Arc::clone(&capture)))
        .finish();

    let runtime = RuntimeBuilder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    subscriber::with_default(subscriber, || {
        runtime.block_on(async {
            let client = HttpClient::new(HttpConfig::default()).expect("HTTP client");
            let request = HttpRequest::new(HttpMethod::Get, format!("{url}/{HTTP_SENTINEL}"))
                .expect("HTTP request");
            let response = client
                .execute_async(request)
                .await
                .expect("async HTTP response");
            assert_eq!(response.status(), 200);
        })
    });

    server.join().expect("HTTP server");
    let output = captured(&capture);
    assert!(
        output.contains("axutils::http"),
        "captured output:\n{output}"
    );
    assert!(
        output.contains("request_complete"),
        "captured output:\n{output}"
    );
    assert_event_count(
        &output,
        "axutils::http",
        "request_complete",
        Some("async"),
        "success",
        1,
    );
    assert_dispatch_count(&output, "async", 1);
    assert!(!output.contains(HTTP_SENTINEL));
    assert!(!output.contains('\u{1b}'));
}

#[test]
#[cfg(any(feature = "sqlx", feature = "sqlx-sqlite"))]
fn captures_sqlx_events_and_exact_row_counts_without_sensitive_context() {
    let capture = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(true)
        .with_max_level(Level::DEBUG)
        .with_writer(Capture(Arc::clone(&capture)))
        .finish();
    let runtime = RuntimeBuilder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");

    subscriber::with_default(subscriber, || {
        runtime.block_on(async {
            let sqlx = SqlxClient::connect(
                SqlxConfig::new("sqlite::memory:")
                    .expect("SQLite config")
                    .with_max_rows(1)
                    .expect("row limit"),
            )
            .await
            .expect("SQLite client");
            let timeout_client = SqlxClient::connect(
                SqlxConfig::new("sqlite::memory:")
                    .expect("timeout SQLite config")
                    .with_acquire_timeout(Duration::from_millis(10))
                    .expect("timeout acquire limit"),
            )
            .await
            .expect("timeout SQLite client");
            let held = timeout_client.begin_async().await.expect("hold connection");
            assert!(matches!(
                timeout_client
                    .execute_async(timeout_client.query("SELECT 1"))
                    .await,
                Err(SqlxError::PoolAcquireTimeout)
            ));
            held.rollback().await.expect("release held connection");
            // The identifier is a fixed test sentinel, not user input; SQLx 0.9 requires this
            // audit marker for intentionally constructed dynamic SQL.
            sqlx.execute_async(sqlx.query(sqlx::AssertSqlSafe(format!(
                "CREATE TABLE {SQL_TEXT_SENTINEL} (value TEXT NOT NULL)"
            ))))
            .await
            .expect("create table");
            sqlx.execute_async(
                sqlx.query(sqlx::AssertSqlSafe(format!(
                    "INSERT INTO {SQL_TEXT_SENTINEL} (value) VALUES (?)"
                )))
                .bind(SQL_SENTINEL),
            )
            .await
            .expect("insert value");
            sqlx.execute_async(
                sqlx.query(sqlx::AssertSqlSafe(format!(
                    "INSERT INTO {SQL_TEXT_SENTINEL} (value) VALUES (?)"
                )))
                .bind(SQL_SENTINEL),
            )
            .await
            .expect("insert second value");
            assert!(matches!(
                sqlx.fetch_all_async(sqlx.query(sqlx::AssertSqlSafe(format!(
                    "SELECT value FROM {SQL_TEXT_SENTINEL}"
                ))),)
                    .await,
                Err(SqlxError::RowLimitExceeded { limit: 1 })
            ));
            assert!(matches!(
                sqlx.fetch_one_async(sqlx.query(sqlx::AssertSqlSafe(format!(
                    "SELECT value FROM {SQL_TEXT_SENTINEL} WHERE 1 = 0"
                ))))
                .await,
                Err(SqlxError::RowNotFound)
            ));
        })
    });

    let output = captured(&capture);
    assert!(
        output.contains("axutils::sqlx"),
        "captured output:\n{output}"
    );
    assert!(output.contains("connect"), "captured output:\n{output}");
    assert!(output.contains("fetch_all"), "captured output:\n{output}");
    assert!(
        output.contains("row_limit_exceeded"),
        "captured output:\n{output}"
    );
    assert!(
        output.contains("pool_acquire_timeout"),
        "captured output:\n{output}"
    );
    assert!(
        output.contains("row_not_found"),
        "captured output:\n{output}"
    );
    let row_limit_events = output
        .lines()
        .filter(|line| {
            has_target(line, "axutils::sqlx")
                && has_field(line, "operation", "fetch_all")
                && has_field(line, "outcome", "error")
                && has_field(line, "error_kind", "row_limit_exceeded")
        })
        .collect::<Vec<_>>();
    assert_eq!(row_limit_events.len(), 1, "captured output:\n{output}");
    assert!(
        row_limit_events[0]
            .split_ascii_whitespace()
            .any(|field| field == "rows=1"),
        "row-limit event must report the retained row count:\n{output}"
    );
    assert_event_count(&output, "axutils::sqlx", "connect", None, "success", 2);
    assert_event_count(&output, "axutils::sqlx", "execute", None, "success", 3);
    assert_event_count(&output, "axutils::sqlx", "execute", None, "error", 1);
    assert_event_count(&output, "axutils::sqlx", "fetch_all", None, "error", 1);
    assert_event_count(&output, "axutils::sqlx", "fetch_one", None, "error", 1);
    assert!(!output.contains(SQL_SENTINEL));
    assert!(!output.contains(SQL_TEXT_SENTINEL));
    assert!(!output.contains('\u{1b}'));
}

#[test]
#[cfg(feature = "config-async")]
fn captures_async_config_events_without_sensitive_context() {
    let capture = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(true)
        .with_max_level(Level::DEBUG)
        .with_writer(Capture(Arc::clone(&capture)))
        .finish();
    let config_path = unique_config_path("async");
    std::fs::write(&config_path, format!(r#"{{"value":"{CONFIG_SENTINEL}"}}"#))
        .expect("write config");
    let runtime = RuntimeBuilder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");

    subscriber::with_default(subscriber, || {
        runtime.block_on(async {
            let value = ConfigLoader::new()
                .load_value_async(&config_path)
                .await
                .expect("async config value");
            assert_eq!(
                value.get("value").and_then(|value| value.as_str()),
                Some(CONFIG_SENTINEL)
            );
        })
    });

    let _ = std::fs::remove_file(&config_path);
    let output = captured(&capture);
    assert!(
        output.contains("axutils::config"),
        "captured output:\n{output}"
    );
    assert!(
        output.contains("mode=\"async\"") || output.contains("mode = \"async\""),
        "captured output:\n{output}"
    );
    assert_event_count(
        &output,
        "axutils::config",
        "read",
        Some("async"),
        "success",
        1,
    );
    assert_event_count(&output, "axutils::config", "parse", None, "success", 1);
    assert!(!output.contains(CONFIG_SENTINEL));
    assert!(!output.contains('\u{1b}'));
}

#[test]
#[cfg(feature = "http")]
fn captures_http_retry_and_timeout_failure_events() {
    let (retry_url, retry_server) = spawn_status_http_server(vec![503, 200]);
    let capture = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(true)
        .with_max_level(Level::DEBUG)
        .with_writer(Capture(Arc::clone(&capture)))
        .finish();

    subscriber::with_default(subscriber, || {
        let retry_policy = RetryPolicy::new()
            .with_max_retries(2)
            .expect("two total attempts")
            .with_backoff(Duration::from_millis(1), Duration::from_millis(1))
            .expect("retry backoff");
        let retry_config = HttpConfig::builder()
            .base_url(&retry_url)
            .expect("retry base URL")
            .request_timeout(Duration::from_secs(1))
            .expect("retry timeout")
            .retry_policy(retry_policy)
            .build()
            .expect("retry config");
        let retry_client = HttpClient::new(retry_config).expect("retry client");
        let response = retry_client
            .execute(
                HttpRequest::new(HttpMethod::Get, format!("/retry/{HTTP_SENTINEL}"))
                    .expect("retry request"),
            )
            .expect("retry response");
        assert_eq!(response.status(), 200);

        let (timeout_url, timeout_server) = spawn_blocked_http_server();
        let timeout_config = HttpConfig::builder()
            .base_url(&timeout_url)
            .expect("timeout base URL")
            .request_timeout(Duration::from_millis(20))
            .expect("timeout request budget")
            .connect_timeout(Duration::from_millis(20))
            .expect("timeout connect budget")
            .retry_policy(
                RetryPolicy::new()
                    .with_max_retries(1)
                    .expect("single timeout attempt"),
            )
            .build()
            .expect("timeout config");
        let timeout_result = HttpClient::new(timeout_config)
            .expect("timeout client")
            .execute(
                HttpRequest::new(HttpMethod::Get, format!("/timeout/{HTTP_SENTINEL}"))
                    .expect("timeout request"),
            );
        timeout_server.finish();
        assert!(
            matches!(
                timeout_result,
                Err(HttpError::Transport {
                    kind: HttpTransportErrorKind::Timeout,
                    ..
                })
            ),
            "unexpected timeout result: {timeout_result:?}"
        );
    });

    retry_server.join().expect("retry server");
    let output = captured(&capture);
    assert!(
        output.contains("request_retry"),
        "captured output:\n{output}"
    );
    assert_event_count(
        &output,
        "axutils::http",
        "request_complete",
        Some("sync"),
        "success",
        1,
    );
    assert_event_count(
        &output,
        "axutils::http",
        "request_complete",
        Some("sync"),
        "error",
        1,
    );
    assert_event_count(
        &output,
        "axutils::http",
        "request_retry",
        Some("sync"),
        "scheduled",
        1,
    );
    assert!(output.contains("scheduled"), "captured output:\n{output}");
    assert!(
        output.contains("error_kind=\"timeout\"") || output.contains("error_kind = \"timeout\"")
    );
    assert!(!output.contains(HTTP_SENTINEL));
    assert!(!output.contains('\u{1b}'));
}

fn captured(buffer: &Arc<Mutex<Vec<u8>>>) -> String {
    String::from_utf8(buffer.lock().expect("capture lock").clone()).expect("UTF-8 logs")
}

fn assert_event_count(
    output: &str,
    target: &str,
    operation: &str,
    mode: Option<&str>,
    outcome: &str,
    expected: usize,
) {
    let actual = output
        .lines()
        .filter(|line| {
            has_target(line, target)
                && has_field(line, "operation", operation)
                && mode.is_none_or(|mode| has_field(line, "mode", mode))
                && has_field(line, "outcome", outcome)
        })
        .count();
    assert_eq!(
        actual, expected,
        "expected {expected} event(s) for target={target}, operation={operation}, mode={mode:?}, outcome={outcome}:\n{output}"
    );
}

#[cfg(feature = "http")]
fn assert_dispatch_count(output: &str, mode: &str, expected: usize) {
    let actual = output
        .lines()
        .filter(|line| {
            has_target(line, "axutils::http")
                && has_field(line, "operation", "request_dispatch")
                && has_field(line, "mode", mode)
                && (has_field(line, "outcome", "direct") || has_field(line, "outcome", "leader"))
        })
        .count();
    assert_eq!(
        actual, expected,
        "expected {expected} normal HTTP dispatch event(s) for mode={mode}:\n{output}"
    );
}

fn has_target(line: &str, target: &str) -> bool {
    line.split_ascii_whitespace()
        .any(|field| field.strip_suffix(':') == Some(target))
}

fn has_field(line: &str, name: &str, value: &str) -> bool {
    line.contains(&format!(r#"{name}="{value}""#))
        || line.contains(&format!(r#"{name} = "{value}""#))
}

#[cfg(feature = "http")]
fn spawn_http_server() -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback HTTP server");
    listener
        .set_nonblocking(true)
        .expect("set loopback HTTP listener nonblocking");
    let address = format!("http://{}", listener.local_addr().expect("server address"));
    let handle = thread::spawn(move || {
        let mut stream = accept_request(&listener, "loopback request");
        read_request(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .expect("write loopback response");
    });
    (address, handle)
}

#[cfg(feature = "http")]
fn spawn_status_http_server(statuses: Vec<u16>) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind status HTTP server");
    listener
        .set_nonblocking(true)
        .expect("set status HTTP listener nonblocking");
    let address = format!("http://{}", listener.local_addr().expect("server address"));
    let handle = thread::spawn(move || {
        for status in statuses {
            let mut stream = accept_request(&listener, "status HTTP request");
            read_request(&mut stream);
            let body = if status >= 500 {
                b"retry".as_slice()
            } else {
                b"ok".as_slice()
            };
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream
                .write_all(response.as_bytes())
                .expect("write status response headers");
            stream.write_all(body).expect("write status response body");
        }
    });
    (address, handle)
}

#[cfg(feature = "http")]
struct BlockedHttpServer {
    release_tx: Option<mpsc::Sender<()>>,
    handle: Option<thread::JoinHandle<()>>,
}

#[cfg(feature = "http")]
impl BlockedHttpServer {
    fn release(&mut self) -> Option<thread::Result<()>> {
        if let Some(tx) = self.release_tx.take() {
            let _ = tx.send(());
        }
        self.handle.take().map(thread::JoinHandle::join)
    }

    fn finish(mut self) {
        if let Some(result) = self.release() {
            result.expect("blocked HTTP server");
        }
    }
}

#[cfg(feature = "http")]
impl Drop for BlockedHttpServer {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

#[cfg(feature = "http")]
fn spawn_blocked_http_server() -> (String, BlockedHttpServer) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind blocked HTTP server");
    listener
        .set_nonblocking(true)
        .expect("set blocked HTTP listener nonblocking");
    let address = format!("http://{}", listener.local_addr().expect("server address"));
    let (release_tx, release_rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream
                        .set_nonblocking(false)
                        .expect("set blocking HTTP I/O");
                    break stream;
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    // 客户端在建连前就耗尽时间预算并释放门控时直接退出，避免 accept 等待超期。
                    match release_rx.try_recv() {
                        Ok(()) | Err(TryRecvError::Disconnected) => return,
                        Err(TryRecvError::Empty) => {}
                    }
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for blocked HTTP request"
                    );
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("accept blocked HTTP request: {error}"),
            }
        };
        read_request(&mut stream);
        // 由客户端完成/超时后再放行关闭连接，杜绝服务端先返回 200 OK 的竞态。
        let _ = release_rx.recv_timeout(Duration::from_secs(5));
    });
    (
        address,
        BlockedHttpServer {
            release_tx: Some(release_tx),
            handle: Some(handle),
        },
    )
}

#[cfg(feature = "http")]
fn accept_request(listener: &TcpListener, label: &str) -> TcpStream {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream
                    .set_nonblocking(false)
                    .expect("set blocking HTTP I/O");
                return stream;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "timed out waiting for {label}");
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => panic!("accept {label}: {error}"),
        }
    }
}

#[cfg(feature = "http")]
fn read_request(stream: &mut TcpStream) {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set server read timeout");
    let mut byte = [0_u8; 1];
    let mut request = Vec::new();
    while request.len() < 64 * 1024 {
        let Ok(read) = stream.read(&mut byte) else {
            break;
        };
        if read == 0 {
            break;
        }
        request.push(byte[0]);
        if request.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let header_text = String::from_utf8_lossy(&request);
    let content_length = header_text
        .lines()
        .find_map(|line| {
            line.strip_prefix("Content-Length:")
                .or_else(|| line.strip_prefix("content-length:"))
        })
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut remaining = content_length;
    while remaining > 0 {
        let Ok(read) = stream.read(&mut byte) else {
            break;
        };
        if read == 0 {
            break;
        }
        remaining = remaining.saturating_sub(read);
    }
}

#[cfg(feature = "config")]
fn unique_config_path(suffix: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "axutils-log-observability-{suffix}-{}-{CONFIG_SENTINEL}.json",
        std::process::id()
    ))
}
