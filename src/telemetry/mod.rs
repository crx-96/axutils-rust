//! 库内 tracing 埋点共用的非公开适配层。

use std::time::{Duration, Instant};

#[cfg(feature = "logging")]
pub(crate) mod application;

#[cfg(feature = "config")]
pub(crate) mod config;
#[cfg(feature = "aes")]
pub(crate) mod crypto;
#[cfg(feature = "email")]
pub(crate) mod email;
#[cfg(feature = "http")]
pub(crate) mod http;
#[cfg(feature = "jwt")]
pub(crate) mod jwt;
#[cfg(feature = "redis")]
pub(crate) mod redis;
#[cfg(feature = "redis-invalidation")]
pub(crate) mod redis_invalidation;
#[cfg(any(
    feature = "sqlx",
    feature = "sqlx-postgres",
    feature = "sqlx-mysql",
    feature = "sqlx-sqlite",
))]
pub(crate) mod sqlx;

/// 生成领域客户端或编解码器初始化的脱敏 tracing 事件。
///
/// `tracing` 要求 `target` 与字段名在调用点以静态字面量展开以构建 `CALLSITE`，
/// 因此通过内部宏统一 5 个领域的 `success`/`error` 分支、字段名与耗时统计。
// 仅在启用对应客户端领域 feature 时被调用，集中保留在模块边界以避免重复维护超长 feature 条件。
#[allow(unused_macros)]
macro_rules! record_client_init_event {
    ($target:literal, $operation:literal, $result:expr, $started:expr, $error_kind:expr) => {
        match $result {
            Ok(()) => ::tracing::debug!(
                target: $target,
                operation = $operation,
                outcome = "success",
                duration_ms = super::duration_ms($started),
            ),
            Err(error) => ::tracing::warn!(
                target: $target,
                operation = $operation,
                outcome = "error",
                error_kind = $error_kind(error),
                duration_ms = super::duration_ms($started),
            ),
        }
    };
}

#[allow(unused_imports)]
pub(crate) use record_client_init_event;

/// 将耗时转换为不会溢出的毫秒数。
// 仅在启用对应领域 feature 时被调用，集中保留在模块边界以避免重复维护超长 feature 条件。
#[allow(dead_code)]
pub(crate) fn duration_ms(start: Instant) -> u64 {
    start.elapsed().as_millis().min(u64::MAX as u128) as u64
}

/// 将持续时间转换为不会溢出的毫秒数。
// 仅在启用对应领域 feature 时被调用，集中保留在模块边界以避免重复维护超长 feature 条件。
#[allow(dead_code)]
pub(crate) fn duration_to_ms(duration: Duration) -> u64 {
    duration.as_millis().min(u64::MAX as u128) as u64
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };

    use tracing::{
        Event, Level, Metadata, Subscriber,
        field::{Field, Visit},
        span, subscriber,
    };

    #[derive(Clone, Debug)]
    struct CapturedEvent {
        target: String,
        level: Level,
        fields: BTreeMap<String, String>,
    }

    struct FieldVisitor<'a> {
        fields: &'a mut BTreeMap<String, String>,
    }

    impl Visit for FieldVisitor<'_> {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.fields
                .insert(field.name().to_owned(), value.to_owned());
        }

        fn record_u64(&mut self, field: &Field, value: u64) {
            self.fields
                .insert(field.name().to_owned(), value.to_string());
        }

        fn record_bool(&mut self, field: &Field, value: bool) {
            self.fields
                .insert(field.name().to_owned(), value.to_string());
        }

        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.fields
                .insert(field.name().to_owned(), format!("{value:?}"));
        }
    }

    struct CaptureSubscriber {
        events: Arc<Mutex<Vec<CapturedEvent>>>,
    }

    impl Subscriber for CaptureSubscriber {
        fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }

        fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}

        fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}

        fn event(&self, event: &Event<'_>) {
            let mut fields = BTreeMap::new();
            event.record(&mut FieldVisitor {
                fields: &mut fields,
            });
            self.events.lock().unwrap().push(CapturedEvent {
                target: event.metadata().target().to_owned(),
                level: *event.metadata().level(),
                fields,
            });
        }

        fn enter(&self, _span: &span::Id) {}

        fn exit(&self, _span: &span::Id) {}
    }

    fn capture_events(action: impl FnOnce()) -> Vec<CapturedEvent> {
        let events = Arc::new(Mutex::new(Vec::new()));
        let subscriber = CaptureSubscriber {
            events: Arc::clone(&events),
        };
        subscriber::with_default(subscriber, action);
        events.lock().unwrap().clone()
    }

    #[test]
    fn duration_helpers_saturate_and_capture_harness_works() {
        assert_eq!(super::duration_to_ms(Duration::from_millis(42)), 42);
        assert_eq!(super::duration_to_ms(Duration::MAX), u64::MAX);
        assert!(super::duration_ms(Instant::now()) < 5_000);

        let events = capture_events(|| {
            tracing::debug!(target: "axutils::test", operation = "probe", count = 3_u64, ok = true);
        });
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].target, "axutils::test");
        assert_eq!(events[0].level, Level::DEBUG);
        assert_eq!(
            events[0].fields.get("operation").map(String::as_str),
            Some("probe")
        );
        assert_eq!(events[0].fields.get("count").map(String::as_str), Some("3"));
        assert_eq!(events[0].fields.get("ok").map(String::as_str), Some("true"));
    }

    #[cfg(feature = "logging")]
    #[test]
    fn application_telemetry_emits_log_init_event() {
        let events = capture_events(super::application::record_init);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].target, "axutils::log");
        assert_eq!(events[0].level, Level::DEBUG);
        assert_eq!(
            events[0].fields.get("operation").map(String::as_str),
            Some("log_init")
        );
        assert_eq!(
            events[0].fields.get("outcome").map(String::as_str),
            Some("success")
        );
    }

    #[cfg(feature = "config")]
    #[test]
    fn config_telemetry_emits_redacted_read_and_parse_events() {
        use crate::config::{ConfigError, ConfigFormat};

        let sentinel = "secret-config-token";
        let events = capture_events(|| {
            let ok_read = Ok("hello".to_owned());
            super::config::record_read("sync", 1024, &ok_read, Instant::now());
            let err_read: Result<String, ConfigError> = Err(ConfigError::FileTooLarge {
                path: sentinel.into(),
                limit: 1024,
            });
            super::config::record_read("async", 1024, &err_read, Instant::now());

            let ok_parse = Ok(());
            super::config::record_parse(ConfigFormat::Env, 12, &ok_parse, Instant::now());
            let err_parse: Result<(), ConfigError> = Err(ConfigError::DuplicateKey {
                key: sentinel.to_owned(),
            });
            super::config::record_parse(ConfigFormat::Json, 12, &err_parse, Instant::now());
        });

        assert_eq!(events.len(), 4);
        assert_eq!(events[0].target, "axutils::config");
        assert_eq!(
            events[0].fields.get("outcome").map(String::as_str),
            Some("success")
        );
        assert_eq!(events[1].level, Level::WARN);
        assert_eq!(
            events[1].fields.get("error_kind").map(String::as_str),
            Some("file_too_large")
        );
        assert_eq!(
            events[2].fields.get("format").map(String::as_str),
            Some("env")
        );
        assert_eq!(
            events[3].fields.get("error_kind").map(String::as_str),
            Some("duplicate_key")
        );
        for event in &events {
            for value in event.fields.values() {
                assert!(!value.contains(sentinel));
            }
        }
    }

    #[cfg(feature = "aes")]
    #[test]
    fn crypto_telemetry_emits_redacted_init_events() {
        use crate::crypto::CryptoError;

        let events = capture_events(|| {
            super::crypto::record_init("aes_init", &Ok(()), Instant::now());
            super::crypto::record_init(
                "aes_init",
                &Err(CryptoError::InvalidKeyLength { length: 7 }),
                Instant::now(),
            );
        });

        assert_eq!(events.len(), 2);
        assert_eq!(events[0].target, "axutils::crypto");
        assert_eq!(
            events[0].fields.get("outcome").map(String::as_str),
            Some("success")
        );
        assert_eq!(events[1].level, Level::WARN);
        assert_eq!(
            events[1].fields.get("error_kind").map(String::as_str),
            Some("invalid_key_length")
        );
    }

    #[cfg(feature = "email")]
    #[test]
    fn email_telemetry_emits_redacted_events() {
        use crate::email::{EmailError, EmailTransportErrorKind};

        let events = capture_events(|| {
            super::email::record_send("sync", &Ok(()), Instant::now());
            super::email::record_send(
                "sync",
                &Err(EmailError::Transport(
                    EmailTransportErrorKind::Authentication,
                )),
                Instant::now(),
            );
            super::email::record_client_init(&Ok(()), Instant::now());
            super::email::record_client_init(&Err(EmailError::AlreadyInitialized), Instant::now());
            #[cfg(feature = "email-async")]
            {
                super::email::record_transport_init(Ok(()));
                super::email::record_transport_init(Err(&EmailError::Transport(
                    EmailTransportErrorKind::Timeout,
                )));
            }
        });

        assert_eq!(events[0].target, "axutils::email");
        assert_eq!(
            events[0].fields.get("operation").map(String::as_str),
            Some("send")
        );
        assert_eq!(
            events[1].fields.get("error_kind").map(String::as_str),
            Some("authentication")
        );
        assert_eq!(
            events[2].fields.get("operation").map(String::as_str),
            Some("client_init")
        );
        assert_eq!(
            events[3].fields.get("error_kind").map(String::as_str),
            Some("already_initialized")
        );
    }

    #[cfg(feature = "http")]
    #[test]
    fn http_telemetry_emits_completion_dispatch_retry_and_init_events() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        use crate::http::{
            HttpClient, HttpConfig, HttpError, HttpMethod, HttpRequest, HttpTransportErrorKind,
            RetryPolicy,
        };

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for raw in [
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 3\r\nConnection: close\r\n\r\nerr",
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0_u8; 512];
                let _ = stream.read(&mut buf);
                stream.write_all(raw.as_bytes()).unwrap();
            }
        });
        let client = HttpClient::new(
            HttpConfig::builder()
                .base_url(format!("http://{addr}"))
                .unwrap()
                .retry_policy(RetryPolicy::new().with_max_retries(1).unwrap())
                .build()
                .unwrap(),
        )
        .unwrap();
        let ok_resp = client.execute(HttpRequest::new(HttpMethod::Get, "/ok").unwrap());
        let status_resp = client.execute(HttpRequest::new(HttpMethod::Get, "/err").unwrap());
        server.join().unwrap();

        let events = capture_events(|| {
            super::http::record_completion("sync", &ok_resp, Instant::now());
            super::http::record_completion("async", &status_resp, Instant::now());

            let err_resp = Err(HttpError::Transport {
                kind: HttpTransportErrorKind::Timeout,
                attempts: 2,
                exhausted: true,
            });
            super::http::record_completion("async", &err_resp, Instant::now());

            super::http::record_dispatch("sync", &HttpMethod::Post, "leader");
            super::http::record_dispatch(
                "async",
                &HttpMethod::Custom("PURGE".to_owned()),
                "bypass",
            );
            super::http::record_retry("async", 1, 2, Duration::from_millis(15), "scheduled");
            super::http::record_client_init(&Ok(()), Instant::now());
            super::http::record_client_init(&Err(HttpError::NotInitialized), Instant::now());
        });

        assert_eq!(events.len(), 8);
        assert_eq!(
            events[0].fields.get("outcome").map(String::as_str),
            Some("success")
        );
        assert_eq!(
            events[0].fields.get("status").map(String::as_str),
            Some("200")
        );
        assert_eq!(events[1].level, Level::WARN);
        assert_eq!(
            events[1].fields.get("outcome").map(String::as_str),
            Some("http_status")
        );
        assert_eq!(
            events[2].fields.get("error_kind").map(String::as_str),
            Some("timeout")
        );
        assert_eq!(
            events[3].fields.get("method").map(String::as_str),
            Some("POST")
        );
        assert_eq!(
            events[4].fields.get("method").map(String::as_str),
            Some("custom")
        );
        assert_eq!(
            events[5].fields.get("delay_ms").map(String::as_str),
            Some("15")
        );
        assert_eq!(
            events[6].fields.get("operation").map(String::as_str),
            Some("client_init")
        );
        assert_eq!(
            events[7].fields.get("error_kind").map(String::as_str),
            Some("not_initialized")
        );
    }

    #[cfg(feature = "jwt")]
    #[test]
    fn jwt_telemetry_emits_redacted_codec_init_events() {
        use crate::jwt::JwtError;

        let events = capture_events(|| {
            super::jwt::record_client_init(&Ok(()), Instant::now());
            super::jwt::record_client_init(&Err(JwtError::MissingSigningKey), Instant::now());
        });

        assert_eq!(events.len(), 2);
        assert_eq!(events[0].target, "axutils::jwt");
        assert_eq!(
            events[0].fields.get("operation").map(String::as_str),
            Some("codec_init")
        );
        assert_eq!(events[1].level, Level::WARN);
        assert_eq!(
            events[1].fields.get("error_kind").map(String::as_str),
            Some("missing_signing_key")
        );
    }

    #[cfg(feature = "redis")]
    #[test]
    fn redis_telemetry_emits_command_connection_and_init_events() {
        use crate::redis::{RedisError, RedisTransportErrorKind};

        let events = capture_events(|| {
            super::redis::record_command("sync", "single", &Ok(()), false, Instant::now());
            super::redis::record_command::<()>(
                "async",
                "cluster",
                &Err(RedisError::CrossSlot),
                true,
                Instant::now(),
            );
            super::redis::record_client_init(&Ok(()), Instant::now());
            super::redis::record_client_init(
                &Err(RedisError::Transport(RedisTransportErrorKind::Server)),
                Instant::now(),
            );
            #[cfg(feature = "redis-async")]
            {
                super::redis::record_connection(
                    "connect",
                    "single",
                    "success",
                    None,
                    Instant::now(),
                );
                super::redis::record_connection(
                    "connect",
                    "cluster",
                    "error",
                    Some(&RedisError::Timeout),
                    Instant::now(),
                );
            }
            #[cfg(feature = "redis-invalidation")]
            super::redis_invalidation::record("delete_failed", 3, Some(&RedisError::CrossSlot));
        });

        assert_eq!(events[0].target, "axutils::redis");
        assert_eq!(
            events[1].fields.get("error_kind").map(String::as_str),
            Some("cross_slot")
        );
        assert_eq!(
            events[3].fields.get("error_kind").map(String::as_str),
            Some("server")
        );
    }

    #[cfg(any(
        feature = "sqlx",
        feature = "sqlx-postgres",
        feature = "sqlx-mysql",
        feature = "sqlx-sqlite",
    ))]
    #[test]
    fn sqlx_telemetry_emits_redacted_events() {
        use crate::sqlx::SqlxError;

        let events = capture_events(|| {
            let err_connect = Err(SqlxError::PoolAcquireTimeout);
            super::sqlx::record_connect(
                super::sqlx::ConnectMetadata {
                    driver: "sqlite",
                    sqlite_memory: true,
                    max_connections: 1,
                    min_connections: 1,
                    acquire_timeout: Duration::from_millis(250),
                    max_rows: 100,
                },
                &err_connect,
                Instant::now(),
            );
            super::sqlx::record_event("fetch_all", "sqlite", 2, 100, &Ok(()), Instant::now());
            super::sqlx::record_event::<()>(
                "fetch_all",
                "sqlite",
                101,
                100,
                &Err(SqlxError::RowLimitExceeded { limit: 100 }),
                Instant::now(),
            );
            super::sqlx::record_client_init(&Ok(()), Instant::now());
            super::sqlx::record_client_init(&Err(SqlxError::NotInitialized), Instant::now());
            super::sqlx::record_init_cleanup(&SqlxError::PoolClosed, Instant::now());
        });

        assert_eq!(events.len(), 6);
        assert_eq!(events[0].target, "axutils::sqlx");
        assert_eq!(
            events[0]
                .fields
                .get("acquire_timeout_ms")
                .map(String::as_str),
            Some("250")
        );
        assert_eq!(
            events[0].fields.get("error_kind").map(String::as_str),
            Some("pool_acquire_timeout")
        );
        assert_eq!(
            events[2].fields.get("error_kind").map(String::as_str),
            Some("row_limit_exceeded")
        );
        assert_eq!(
            events[5].fields.get("operation").map(String::as_str),
            Some("client_init_cleanup")
        );
        assert_eq!(
            events[5].fields.get("error_kind").map(String::as_str),
            Some("pool_closed")
        );
    }
}
