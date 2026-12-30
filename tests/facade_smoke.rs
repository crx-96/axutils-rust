//! `axutils` 4.0 L4 根聚合门面端到端冒烟测试。
//!
//! 覆盖默认零第三方依赖的 5 个基础子包（`core`/`codec`/`text`/`time`/`fs`）以及
//! 按正交 feature 门控导出的全部 12 个领域子包，确保所有公共重导出路径与基础契约连通。

use std::path::PathBuf;

use axutils::{
    cell::GlobalCell,
    codec::{TextEncoding, hex},
    concurrency::KeyedAdmission,
    core::error::ErrorCategory,
    fs, path,
    secret::Redacted,
    text::{duration, format as text_format, mask, validate},
    time::{DateTimeTemplate, TimeZoneOffset, UnixTimestamp},
    tree,
};

#[test]
fn default_zero_dep_facade_modules_work_end_to_end() {
    // L0: core 及其顶层直出模块
    let cell = GlobalCell::new();
    cell.with_scoped(42_u32, || {
        assert_eq!(*cell.get().unwrap(), 42);
    });
    assert_eq!(ErrorCategory::Timeout.as_str(), "timeout");
    let admission = KeyedAdmission::new(2);
    let _permit = admission.try_enter("facade-key").unwrap();
    let forest = tree::build_forest(
        vec![(1_u32, None), (2_u32, Some(1_u32))],
        4,
        |item| item.0,
        |item| item.1,
        |item| item.0,
    )
    .unwrap();
    assert_eq!(forest.len(), 1);
    assert_eq!(forest[0].children.len(), 1);
    assert_eq!(path::normalize("a/./b/../c"), PathBuf::from("a/c"));
    assert_eq!(format!("{:?}", Redacted::new("top-secret")), "[REDACTED]");

    // L1: codec 默认零依赖（hex + UTF-8）
    let encoded_hex = hex::encode_lower([0xde, 0xad, 0xbe, 0xef]).unwrap();
    assert_eq!(encoded_hex, "deadbeef");
    assert_eq!(
        hex::decode(&encoded_hex).unwrap(),
        vec![0xde, 0xad, 0xbe, 0xef]
    );
    assert_eq!(TextEncoding::Utf8.decode(b"axutils").unwrap(), "axutils");

    // L1: text 默认零依赖（HTML 转义、占位符、掩码、时长、邮箱/大陆手机校验）
    assert_eq!(text_format::escape_html("<a&b>"), "&lt;a&amp;b&gt;");
    assert_eq!(
        text_format::replace_placeholders("hi {name}", &[("{name}", "4.0")]),
        "hi 4.0"
    );
    assert!(validate::is_email("user@example.com"));
    assert!(validate::is_phone_cn("13800138000"));
    assert_eq!(duration::seconds_to_human(65), "1分钟5秒");
    assert_eq!(
        mask::mask("13800138000", &[(3, 7)], None),
        Some("138****8000".to_owned())
    );

    // L1: time 默认零依赖（UnixTimestamp、TimeZoneOffset、DateTimeTemplate）
    let ts = UnixTimestamp::now().unwrap();
    assert!(ts.seconds() > 0);
    let offset = TimeZoneOffset::from_hours(8).unwrap();
    assert_eq!(offset.as_seconds(), 8 * 3600);
    let _tpl = DateTimeTemplate::ISO_DATE;

    // L2: fs 默认零依赖（同步有界读写检查）
    assert!(!fs::try_exists("nonexistent_axutils_facade_probe_40").unwrap());
}

#[cfg(feature = "codec-int")]
#[test]
fn facade_codec_int_works() {
    use axutils::codec::int::{self, IntegerBuffer};

    let mut buf = IntegerBuffer::new();
    assert_eq!(int::integer_to_str(42_i32, &mut buf), "42");
}

#[cfg(feature = "codec-float")]
#[test]
fn facade_codec_float_works() {
    use axutils::codec::float::{self, FloatBuffer};

    let mut buf = FloatBuffer::default();
    assert_eq!(float::float_to_str(1.25_f64, &mut buf), "1.25");
}

#[cfg(feature = "codec-uuid")]
#[test]
fn facade_codec_uuid_works() {
    use axutils::codec::uuid::{self, UuidBuffer};

    let id = uuid::string_to_uuid("550e8400-e29b-41d4-a716-446655440000").unwrap();
    let mut buf = UuidBuffer::new();
    assert_eq!(
        uuid::uuid_to_str(&id, &mut buf),
        "550e8400-e29b-41d4-a716-446655440000"
    );
}

#[cfg(feature = "base64")]
#[test]
fn facade_base64_works() {
    use axutils::codec::base64::{self, Base64Options};

    assert_eq!(
        base64::encode(b"axutils", Base64Options::STANDARD).unwrap(),
        "YXh1dGlscw=="
    );
}

#[cfg(feature = "aes")]
#[test]
fn facade_crypto_aes_works() {
    use axutils::crypto::{self, AesCipher, AesMode};

    let cipher = AesCipher::from_key_bytes([0x11; 32], AesMode::Gcm).unwrap();
    let ct = cipher.encrypt(b"hello-4.0").unwrap();
    assert_eq!(cipher.decrypt(ct).unwrap(), b"hello-4.0");
    let _ = crypto::global_aes();
}

#[cfg(feature = "md5")]
#[test]
fn facade_crypto_md5_works() {
    use axutils::crypto::md5_hex;

    assert_eq!(md5_hex(b"hello"), "5d41402abc4b2a76b9719d911017c592");
}

#[cfg(feature = "secure-random")]
#[test]
fn facade_crypto_secure_random_works() {
    use axutils::crypto::secure_random_bytes;

    assert_eq!(secure_random_bytes(16).unwrap().len(), 16);
}

#[cfg(feature = "jwt")]
#[test]
fn facade_jwt_works() {
    use axutils::jwt::{
        self, JwtAlgorithm, JwtCodec, JwtSigningKey, JwtValidation, JwtVerificationKey,
    };
    use serde_json::{Value, json};

    let codec = JwtCodec::duplex(
        JwtAlgorithm::Hs256,
        JwtSigningKey::from_hmac_secret([0x22; 32]).unwrap(),
        JwtVerificationKey::from_hmac_secret([0x22; 32]).unwrap(),
        JwtValidation::new().with_require_exp(false),
    )
    .unwrap();
    let token = codec.encode(&json!({ "sub": "facade" })).unwrap();
    let decoded: Value = codec.decode(&token).unwrap();
    assert_eq!(decoded["sub"], "facade");
    let _ = jwt::global();
}

#[cfg(feature = "config")]
#[test]
fn facade_config_works() {
    use axutils::config::{ConfigFormat, ConfigLoader};

    let loader = ConfigLoader::new();
    let val = loader
        .parse_value(r#"{"service":"axutils"}"#, ConfigFormat::Json)
        .unwrap();
    assert_eq!(val.get("service").and_then(|v| v.as_str()), Some("axutils"));
}

#[cfg(feature = "log")]
#[test]
fn facade_log_works() {
    use axutils::log::{self, LogConfig};

    let cfg = LogConfig::new();
    let (_dispatch, _guard) = log::build_dispatch(&cfg).unwrap();
}

#[cfg(feature = "rt")]
#[test]
fn facade_rt_works() {
    use axutils::rt::{self, RtConfig};

    let cfg = RtConfig::new();
    let out = rt::run(&cfg, async { 7_u8 }).unwrap();
    assert_eq!(out, 7);
}

#[cfg(feature = "scheduler")]
#[test]
fn facade_scheduler_works() {
    use axutils::scheduler::{self, Scheduler, SchedulerConfig};

    let sched = Scheduler::new(SchedulerConfig::default()).unwrap();
    sched.shutdown();
    let _ = scheduler::global();
}

#[cfg(feature = "http-sync")]
#[test]
fn facade_http_sync_works() {
    use axutils::http::{self, HttpClient, HttpConfig};

    let client = HttpClient::new(HttpConfig::default()).unwrap();
    assert!(format!("{client:?}").contains("HttpClient"));
    let _ = http::global_sync();
}

#[cfg(feature = "http-async")]
#[test]
fn facade_http_async_works() {
    use axutils::http::{self, AsyncHttpClient, HttpConfig};

    let client = AsyncHttpClient::new(HttpConfig::default()).unwrap();
    assert!(format!("{client:?}").contains("AsyncHttpClient"));
    let _ = http::global_async();
}

#[cfg(feature = "redis-sync")]
#[test]
fn facade_redis_sync_works() {
    use axutils::redis::{self, RedisClient, RedisConfig};

    let cfg = RedisConfig::single("redis://127.0.0.1:6379/0").unwrap();
    let client = RedisClient::new(cfg).unwrap();
    assert!(!client.is_cluster());
    let _ = redis::global();
}

#[cfg(feature = "redis-async")]
#[test]
fn facade_redis_async_works() {
    use axutils::redis::{self, AsyncRedisClient, RedisConfig};

    let cfg = RedisConfig::single("redis://127.0.0.1:6379/0").unwrap();
    let client = AsyncRedisClient::new(cfg).unwrap();
    assert!(!client.is_cluster());
    let _ = redis::global_async();
}

#[cfg(feature = "sql-sqlite")]
#[tokio::test]
async fn facade_sql_sqlite_works() {
    use axutils::sql::{self, SqlConfig, SqliteClient};

    let cfg = SqlConfig::new("sqlite::memory:").unwrap();
    let client = SqliteClient::connect(cfg).await.unwrap();
    client.close().await.unwrap();
    let _ = sql::global_sqlite();
}

#[cfg(feature = "email-sync")]
#[test]
fn facade_email_sync_works() {
    use axutils::email::{EmailClient, EmailConfig, EmailSecurity};

    let cfg = EmailConfig::builder()
        .host("smtp.example.com")
        .port(587)
        .security(EmailSecurity::StartTls)
        .credentials("sender@example.com", "app-password")
        .from_email("sender@example.com")
        .build()
        .unwrap();
    let _client = EmailClient::new(cfg).unwrap();
}

#[cfg(feature = "email-async")]
#[test]
fn facade_email_async_works() {
    use axutils::email::{AsyncEmailClient, EmailConfig, EmailSecurity};

    let cfg = EmailConfig::builder()
        .host("smtp.example.com")
        .port(587)
        .security(EmailSecurity::StartTls)
        .credentials("sender@example.com", "app-password")
        .from_email("sender@example.com")
        .build()
        .unwrap();
    let _client = AsyncEmailClient::new(cfg).unwrap();
}

#[cfg(feature = "codec-serde")]
#[test]
fn facade_codec_serde_works() {
    use axutils::codec::serde::{decimal_i64, patch};
    use serde::Deserialize;

    #[derive(Debug, PartialEq, Eq, Deserialize)]
    struct Row {
        #[serde(deserialize_with = "decimal_i64::deserialize")]
        id: i64,
        #[serde(default, deserialize_with = "patch::deserialize_present")]
        note: Option<Option<String>>,
    }

    let parsed: Row = serde_json::from_str(r#"{"id":"9007199254740993","note":null}"#).unwrap();
    assert_eq!(parsed.id, 9_007_199_254_740_993);
    assert_eq!(parsed.note, Some(None));
}

#[cfg(feature = "sha256")]
#[test]
fn facade_crypto_sha256_works() {
    use axutils::crypto::sha256_hex;

    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[cfg(feature = "hmac")]
#[test]
fn facade_crypto_hmac_works() {
    use axutils::crypto::{HmacSha256Key, hmac_sha256, verify_hmac_sha256};

    let key = HmacSha256Key::from_bytes(b"facade-hmac-key").unwrap();
    let mac = hmac_sha256(&key, b"payload");
    assert!(verify_hmac_sha256(&key, b"payload", &mac));
}

#[cfg(feature = "constant-time")]
#[test]
fn facade_crypto_constant_time_works() {
    use axutils::crypto::constant_time_eq;

    assert!(constant_time_eq(b"axutils", b"axutils"));
    assert!(!constant_time_eq(b"axutils", b"axutilz"));
}

#[cfg(feature = "axum")]
#[test]
fn facade_axum_works() {
    use axutils::axum::{self, AxumApp, AxumConfig};

    let _builder = AxumApp::new()
        .into_server_builder()
        .unwrap()
        .config(AxumConfig::new());
    let _ = axum::global_server();
}

#[cfg(feature = "axum-pagination")]
#[test]
fn facade_axum_pagination_works() {
    use axutils::axum::pagination::Pagination;

    assert_eq!(Pagination::new(2, 25).checked_offset(), Some(25));
}

#[cfg(feature = "image")]
#[test]
fn facade_image_works() {
    use std::io::Cursor;

    use axutils::image::{ImageFormat, ImageLimits, ImageValidationError, validate_image_reader};

    let err = validate_image_reader(
        Cursor::new(Vec::<u8>::new()),
        0,
        &[ImageFormat::Png],
        &ImageLimits::default(),
    )
    .unwrap_err();
    assert_eq!(err, ImageValidationError::EmptyInput);
}

#[cfg(feature = "image-async")]
#[test]
fn facade_image_async_pool_works() {
    use axutils::image::ImageValidationPool;

    let pool = ImageValidationPool::new(2).unwrap();
    assert_eq!(pool.max_concurrency(), 2);
}
