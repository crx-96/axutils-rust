#![cfg(feature = "tracing")]

use std::io::Write;
use std::sync::{Arc, Mutex};

#[cfg(feature = "aes")]
use axutils::{crypto::AesMode, utils::CryptoUtils};
#[cfg(feature = "email")]
use axutils::{
    email::{EmailConfig, EmailSecurity},
    utils::EmailUtils,
};
#[cfg(feature = "http")]
use axutils::{http::HttpConfig, utils::HttpUtils};
#[cfg(feature = "jwt")]
use axutils::{
    jwt::{JwtAlgorithm, JwtConfig, JwtSigningKey, JwtValidation},
    utils::JwtUtils,
};
#[cfg(feature = "redis")]
use axutils::{
    redis::{RedisError, RedisTransportErrorKind},
    utils::RedisUtils,
};
#[cfg(any(feature = "sqlx", feature = "sqlx-sqlite"))]
use axutils::{sqlx::SqlxConfig, utils::SqlxUtils};
#[cfg(any(feature = "sqlx", feature = "sqlx-sqlite"))]
use tokio::runtime::Builder as RuntimeBuilder;
use tracing::{Level, subscriber};
use tracing_subscriber::fmt::writer::MakeWriter;

#[cfg(feature = "redis")]
#[path = "support/redis_server.rs"]
mod redis_server;
#[cfg(feature = "redis")]
use redis_server::RedisTestServer;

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

fn capture_for(action: impl FnOnce()) -> String {
    let capture = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(true)
        .with_max_level(Level::DEBUG)
        .with_writer(Capture(Arc::clone(&capture)))
        .finish();
    subscriber::with_default(subscriber, action);
    let bytes = capture.lock().expect("capture lock").clone();
    String::from_utf8(bytes).expect("UTF-8 logs")
}

fn assert_event_count(output: &str, target: &str, operation: &str, outcome: &str, expected: usize) {
    let count = output
        .lines()
        .filter(|line| {
            has_target(line, target)
                && has_field(line, "operation", operation)
                && has_field(line, "outcome", outcome)
        })
        .count();
    assert_eq!(
        count, expected,
        "expected {expected} event(s) for target={target}, operation={operation}, outcome={outcome}:\n{output}"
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

fn assert_single_success_event(output: &str, target: &str, operation: &str) {
    assert_event_count(output, target, operation, "success", 1);
    assert!(!output.contains('\u{1b}'));
}

#[test]
fn tracing_minimal_feature_exercises_scoped_lifecycle_capture() {
    let output = capture_for(|| {
        tracing::debug!(
            target: "axutils::lifecycle_test",
            operation = "scoped_capture",
            outcome = "success",
        );
    });

    assert_single_success_event(&output, "axutils::lifecycle_test", "scoped_capture");
}

#[test]
#[cfg(feature = "http")]
fn captures_http_init_without_base_url() {
    const URL_SENTINEL: &str = "AXUTILS_HTTP_CONFIG_SECRET";
    let output = capture_for(|| {
        let config = HttpConfig::builder()
            .base_url(format!("https://{URL_SENTINEL}.example.com"))
            .expect("HTTP config URL")
            .build()
            .expect("HTTP config");
        HttpUtils::init(config).expect("HTTP utility init");
    });
    assert_single_success_event(&output, "axutils::http", "client_init");
    assert!(!output.contains(URL_SENTINEL));
}

#[test]
#[cfg(feature = "redis")]
fn captures_redis_init_without_credentials_or_url() {
    const PASSWORD_SENTINEL: &str = "AXUTILS_REDIS_PASSWORD_SECRET";
    let rejected = RedisTestServer::start(|command| {
        Some(if command[0] == "AUTH" {
            b"-WRONGPASS AXUTILS_REDIS_PASSWORD_SECRET\r\n"
        } else {
            b"+OK\r\n"
        })
    });
    let rejected_url = format!("redis://:{PASSWORD_SENTINEL}@{}/0", rejected.address);
    let failure = capture_for(|| {
        assert_eq!(
            RedisUtils::init(redis_server::test_config(&rejected_url)),
            Err(RedisError::Transport(
                RedisTransportErrorKind::Authentication
            ))
        );
    });
    assert!(!RedisUtils::is_initialized());
    assert_event_count(&failure, "axutils::redis", "client_init", "error", 1);
    assert_event_count(&failure, "axutils::redis", "client_init", "success", 0);
    assert!(has_field(&failure, "error_kind", "authentication"));
    assert!(!failure.contains(PASSWORD_SENTINEL));
    assert!(!failure.contains(&rejected_url));
    drop(rejected);

    let server = RedisTestServer::start(|command| {
        Some(if command[0] == "PING" {
            b"+PONG\r\n"
        } else {
            b"+OK\r\n"
        })
    });
    let url = format!("redis://:{PASSWORD_SENTINEL}@{}/0", server.address);
    let output = capture_for(|| {
        RedisUtils::init(redis_server::test_config(&url)).expect("Redis utility init");
    });
    assert_single_success_event(&output, "axutils::redis", "client_init");
    assert!(
        server
            .commands
            .lock()
            .unwrap()
            .iter()
            .any(|name| name == "AUTH")
    );
    assert!(
        server
            .commands
            .lock()
            .unwrap()
            .iter()
            .any(|name| name == "PING")
    );
    assert!(!output.contains(PASSWORD_SENTINEL));
    assert!(!output.contains(&url));
}

#[test]
#[cfg(feature = "email")]
fn captures_email_init_without_account_data() {
    const HOST_SENTINEL: &str = "smtp-secret.example.com";
    const PASSWORD_SENTINEL: &str = "AXUTILS_EMAIL_PASSWORD_SECRET";
    let output = capture_for(|| {
        EmailUtils::init(
            EmailConfig::new(
                HOST_SENTINEL,
                465,
                EmailSecurity::ImplicitTls,
                "sender@example.com",
                PASSWORD_SENTINEL,
                "sender@example.com",
            )
            .expect("email config"),
        )
        .expect("email utility init");
    });
    assert_single_success_event(&output, "axutils::email", "client_init");
    assert!(!output.contains(HOST_SENTINEL));
    assert!(!output.contains(PASSWORD_SENTINEL));
}

#[test]
#[cfg(feature = "jwt")]
fn captures_jwt_init_without_secret() {
    const SECRET_SENTINEL: &[u8; 32] = b"AXUTILS_JWT_SECRET_KEY_32_BYTES!";
    let output = capture_for(|| {
        JwtUtils::init(
            JwtConfig::new(
                JwtAlgorithm::Hs256,
                Some(JwtSigningKey::from_hmac_secret(SECRET_SENTINEL).expect("JWT key")),
                None,
                JwtValidation::new(),
            )
            .expect("JWT config"),
        )
        .expect("JWT utility init");
    });
    assert_single_success_event(&output, "axutils::jwt", "codec_init");
    assert!(!output.contains("AXUTILS_JWT_SECRET"));
    assert!(!output.contains(&format!("{SECRET_SENTINEL:?}")));
}

#[test]
#[cfg(feature = "aes")]
fn captures_aes_init_without_key_material() {
    const KEY_SENTINEL: &[u8; 32] = b"AXUTILS_AES_SECRET_KEY_32_BYTES!";
    let output = capture_for(|| {
        CryptoUtils::aes_init_from_bytes(KEY_SENTINEL, AesMode::Gcm).expect("AES utility init");
    });
    assert_single_success_event(&output, "axutils::crypto", "aes_init_from_bytes");
    assert!(!output.contains("AXUTILS_AES_SECRET"));
    assert!(!output.contains(&format!("{KEY_SENTINEL:?}")));
}

#[test]
#[cfg(any(feature = "sqlx", feature = "sqlx-sqlite"))]
fn captures_sqlx_global_init_once() {
    let output = capture_for(|| {
        let runtime = RuntimeBuilder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        runtime.block_on(async {
            SqlxUtils::init_async(SqlxConfig::new("sqlite::memory:").expect("SQLite config"))
                .await
                .expect("SQLx utility init");
        });
    });
    assert_single_success_event(&output, "axutils::sqlx", "client_init");
    assert_event_count(&output, "axutils::sqlx", "connect", "success", 1);
}
