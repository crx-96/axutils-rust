//! `axutils-config` 统一集成测试套件。
//!
//! 覆盖 5 种配置格式有类型/无类型加载、零搬移 BOM 剥离、`.env` 插值与 `proptest`
//! 词法属性测试、512 层恶意嵌套 JSON/TOML/YAML 强类型反序列化拦截、异步读取、
//! `tracing` 门控与 `ConfigError` 全链路脱敏。

use std::{
    collections::BTreeMap,
    error::Error,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use axutils_config::{
    ConfigError, ConfigFormat, ConfigLoader, ConfigValue, load, load_as, load_value, load_value_as,
    parse, parse_value,
};
use axutils_core::error::{ErrorCategory, ErrorMeta};
use proptest::prelude::*;
use serde::Deserialize;

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempConfigFile {
    path: PathBuf,
}

impl TempConfigFile {
    fn new(name: &str, contents: impl AsRef<[u8]>) -> Self {
        let base = option_env!("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let _ = fs::create_dir_all(&base);
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("axutils-cfg-{}-{seq}-{name}", std::process::id()));
        fs::write(&path, contents).expect("write temp config file");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempConfigFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Debug, Deserialize, PartialEq)]
struct Server {
    host: String,
    port: u16,
    tls: bool,
}

#[derive(Debug, Deserialize, PartialEq)]
struct AppConfig {
    server: Server,
}

#[test]
fn loader_limits_format_inference_and_bom_stripping() {
    assert!(matches!(
        ConfigLoader::new().with_max_bytes(0),
        Err(ConfigError::InvalidLimit)
    ));
    assert!(matches!(
        ConfigLoader::new().with_max_bytes(16 * 1024 * 1024 + 1),
        Err(ConfigError::InvalidLimit)
    ));
    assert!(matches!(
        ConfigLoader::new().with_max_depth(0),
        Err(ConfigError::InvalidLimit)
    ));
    assert!(matches!(
        ConfigLoader::new().with_max_depth(257),
        Err(ConfigError::InvalidLimit)
    ));

    let loader = ConfigLoader::new()
        .with_max_bytes(2048)
        .unwrap()
        .with_max_depth(32)
        .unwrap()
        .with_env_substitution(false);
    assert_eq!(loader.max_bytes(), 2048);
    assert_eq!(loader.max_depth(), 32);
    assert!(!loader.env_substitution());

    assert_eq!(
        ConfigFormat::from_path("app.JSON").unwrap(),
        ConfigFormat::Json
    );
    assert_eq!(ConfigFormat::from_path(".ENV").unwrap(), ConfigFormat::Env);
    assert_eq!(
        ConfigFormat::from_path(".env.production").unwrap(),
        ConfigFormat::Env
    );
    assert_eq!(ConfigFormat::from_path("a.env").unwrap(), ConfigFormat::Env);
    assert_eq!(ConfigFormat::Json.as_str(), "json");
    assert_eq!(ConfigFormat::Env.as_str(), "env");
    assert!(matches!(
        ConfigFormat::from_path("config.unknown"),
        Err(ConfigError::UnknownExtension)
    ));
    assert!(matches!(
        ConfigFormat::from_path("noext"),
        Err(ConfigError::UnknownExtension)
    ));

    // UTF-8 BOM 零搬移剥离（同步加载 JSON 与显式格式覆盖）。
    let bom_json = TempConfigFile::new(
        "bom.json",
        b"\xEF\xBB\xBF{\"server\":{\"host\":\"localhost\",\"port\":8080,\"tls\":true}}",
    );
    let value = load_value(bom_json.path()).unwrap();
    assert_eq!(
        value.get("server.host").and_then(ConfigValue::as_str),
        Some("localhost")
    );
    assert_eq!(
        value.get("server.port").and_then(ConfigValue::as_i64),
        Some(8080)
    );
    assert_eq!(
        value.get("server.tls").and_then(ConfigValue::as_bool),
        Some(true)
    );
    assert_eq!(value.kind(), "table");

    let typed: AppConfig = load(bom_json.path()).unwrap();
    assert_eq!(typed.server.port, 8080);

    let txt_json = TempConfigFile::new("override.txt", br#"{"port": 9000}"#);
    assert_eq!(
        load_value_as(txt_json.path(), ConfigFormat::Json)
            .unwrap()
            .get("port")
            .and_then(ConfigValue::as_i64),
        Some(9000)
    );
    #[derive(Deserialize)]
    struct OnlyPort {
        port: u16,
    }
    let only: OnlyPort = load_as(txt_json.path(), ConfigFormat::Json).unwrap();
    assert_eq!(only.port, 9000);

    // 超大文件与非法 UTF-8。
    let too_large = TempConfigFile::new("large.json", vec![b'a'; 1025]);
    assert!(matches!(
        ConfigLoader::new()
            .with_max_bytes(1024)
            .unwrap()
            .load_value(too_large.path()),
        Err(ConfigError::FileTooLarge { limit: 1024, .. })
    ));
    let non_utf8 = TempConfigFile::new("bad.json", [0xff, 0xfe, 0xfd]);
    assert!(matches!(
        load_value(non_utf8.path()),
        Err(ConfigError::NotUtf8 { .. })
    ));
    assert!(matches!(
        load_value("does-not-exist-axutils-config.json"),
        Err(ConfigError::Io {
            kind: io::ErrorKind::NotFound,
            ..
        })
    ));
}

#[test]
fn json_explicit_stack_depth_duplicate_keys_and_numbers() {
    // 512 层恶意嵌套 JSON：无类型与强类型反序列化均应稳定返回 DepthLimitExceeded 而不爆栈。
    let mut deep_512 = String::from("0");
    for _ in 0..512 {
        deep_512 = format!(r#"{{"n":{deep_512}}}"#);
    }
    let loader = ConfigLoader::new();
    assert_eq!(
        loader.parse_value(&deep_512, ConfigFormat::Json),
        Err(ConfigError::DepthLimitExceeded { limit: 64 })
    );
    assert_eq!(
        loader.parse::<ConfigValue>(&deep_512, ConfigFormat::Json),
        Err(ConfigError::DepthLimitExceeded { limit: 64 })
    );
    #[derive(Debug, Deserialize, PartialEq)]
    #[allow(dead_code)]
    struct IgnoreUnknown {
        port: Option<u16>,
    }
    // 即使隐藏在结构体忽略的未知字段中，512 层嵌套也必须被 DepthBudgetDeserializer 拦截。
    let deep_in_ignored = format!(r#"{{"port":80,"extra":{deep_512}}}"#);
    assert_eq!(
        loader.parse::<IgnoreUnknown>(&deep_in_ignored, ConfigFormat::Json),
        Err(ConfigError::DepthLimitExceeded { limit: 64 })
    );

    // 256 层最大合法深度：超出 serde_json 默认 128 限制，显式栈无类型解析与析构均正常。
    let mut depth_256 = String::from("null");
    for _ in 0..256 {
        depth_256 = format!(r#"{{"a":{depth_256}}}"#);
    }
    let max_loader = ConfigLoader::new().with_max_depth(256).unwrap();
    let parsed_256 = max_loader
        .parse_value(&depth_256, ConfigFormat::Json)
        .unwrap();
    drop(parsed_256);
    assert_eq!(
        max_loader.parse_value(&format!("[{depth_256}]"), ConfigFormat::Json),
        Err(ConfigError::DepthLimitExceeded { limit: 256 })
    );

    // 单遍重复键检查：含冒号与 NUL 的键名也能被 &Cell 完整保留（无 NUL 哨兵截断）。
    let tricky_dup = "{\"a\\u0000:b\": 1, \"a\\u0000:b\": 2}";
    assert_eq!(
        parse_value(tricky_dup, ConfigFormat::Json),
        Err(ConfigError::DuplicateKey {
            key: String::from("a\0:b"),
        })
    );
    assert_eq!(
        parse::<BTreeMap<String, i64>>(tricky_dup, ConfigFormat::Json),
        Err(ConfigError::DuplicateKey {
            key: String::from("a\0:b"),
        })
    );
    // 未知字段内部的重复键同样在单遍中被拦截。
    let dup_in_ignored = r#"{"port":80,"extra":{"k":1,"k":2}}"#;
    assert_eq!(
        parse::<IgnoreUnknown>(dup_in_ignored, ConfigFormat::Json),
        Err(ConfigError::DuplicateKey {
            key: String::from("k"),
        })
    );

    // 数字边界、-0.0 符号保留、越界与尾随垃圾拒绝。
    let neg_zero = parse_value("-0", ConfigFormat::Json)
        .unwrap()
        .as_f64()
        .unwrap();
    assert_eq!(neg_zero.to_bits(), (-0.0_f64).to_bits());
    assert_eq!(
        parse_value(r#"{"count": 18446744073709551615}"#, ConfigFormat::Json),
        Err(ConfigError::ValueOutOfRange {
            key: String::from("count"),
        })
    );
    assert_eq!(
        parse_value("[\n  1e99999999999]", ConfigFormat::Json),
        Err(ConfigError::Parse {
            format: "json",
            line: Some(2),
            column: Some(14),
        })
    );
    assert!(matches!(
        parse_value(r#"{"a":1} trailing"#, ConfigFormat::Json),
        Err(ConfigError::Parse { format: "json", .. })
    ));
}

#[test]
fn env_parsing_interpolation_lenient_typing_and_budget() {
    let text = "\
# comment
export HOST = localhost # inline comment
PORT = '8080'
TLS = true
RATIO = 1.25
GREETING = \"hello, ${HOST}\\n\\$RAW\"
";
    let value = parse_value(text, ConfigFormat::Env).unwrap();
    assert_eq!(
        value.get("HOST").and_then(ConfigValue::as_str),
        Some("localhost")
    );
    assert_eq!(
        value.get("PORT").and_then(ConfigValue::as_str),
        Some("8080")
    );
    assert_eq!(
        value.get("GREETING").and_then(ConfigValue::as_str),
        Some("hello, localhost\n$RAW")
    );

    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(rename_all = "UPPERCASE")]
    struct EnvConfig {
        host: String,
        port: u16,
        tls: bool,
        ratio: f64,
        greeting: String,
    }
    let typed: EnvConfig = parse(text, ConfigFormat::Env).unwrap();
    assert_eq!(typed.port, 8080);
    assert!(typed.tls);
    assert_eq!(typed.ratio, 1.25);

    // 重复键、前向引用与关闭环境回退。
    assert_eq!(
        parse_value("K=1\nK=2\n", ConfigFormat::Env),
        Err(ConfigError::DuplicateKey {
            key: String::from("K"),
        })
    );
    assert_eq!(
        ConfigLoader::new()
            .with_env_substitution(false)
            .parse_value("A=\"${LATER}\"\nLATER=1\n", ConfigFormat::Env),
        Err(ConfigError::UndefinedVariable {
            key: String::from("LATER"),
            line: 1,
        })
    );
    assert!(matches!(
        ConfigLoader::new()
            .with_max_bytes(1024)
            .unwrap()
            .parse_value(
                &format!("A={}\nB=\"${{A}}${{A}}\"\n", "x".repeat(600)),
                ConfigFormat::Env
            ),
        Err(ConfigError::ExpandedValueTooLarge { limit: 1024 })
    ));

    // 宽松类型不匹配返回 TypeMismatch。
    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct BoolCfg {
        flag: bool,
    }
    assert_eq!(
        parse::<BoolCfg>("flag=yes\n", ConfigFormat::Env).unwrap_err(),
        ConfigError::TypeMismatch {
            key: String::from("flag"),
            expected: "bool",
        }
    );
}

proptest! {
    #[test]
    fn env_roundtrips_arbitrary_valid_keys_and_single_quoted_values(
        key in "[A-Za-z_][A-Za-z0-9_]{0,24}",
        val in "[^'\r\n]{0,64}",
    ) {
        let input = format!("{key}='{val}'\n");
        let parsed = ConfigLoader::new()
            .with_env_substitution(false)
            .parse_value(&input, ConfigFormat::Env)
            .expect("valid single-quoted env entry must parse");
        prop_assert_eq!(parsed.get(&key).and_then(ConfigValue::as_str), Some(val.as_str()));
    }

    #[test]
    fn env_scanner_never_panics_on_arbitrary_utf8(raw in "\\PC{0,128}") {
        let _ = ConfigLoader::new()
            .with_env_substitution(false)
            .parse_value(&raw, ConfigFormat::Env);
    }
}

#[cfg(feature = "toml")]
#[test]
fn toml_explicit_stack_depth_512_datetimes_and_numbers() {
    assert_eq!(
        ConfigFormat::from_path("app.toml").unwrap(),
        ConfigFormat::Toml
    );
    assert_eq!(ConfigFormat::Toml.as_str(), "toml");

    // 512 层恶意嵌套 TOML 数组：无类型与强类型反序列化均应稳定触发 DepthLimitExceeded。
    let deep_toml = format!("a = {}0{}\n", "[".repeat(512), "]".repeat(512));
    let loader = ConfigLoader::new();
    assert_eq!(
        loader.parse_value(&deep_toml, ConfigFormat::Toml),
        Err(ConfigError::DepthLimitExceeded { limit: 64 })
    );
    assert_eq!(
        loader.parse::<ConfigValue>(&deep_toml, ConfigFormat::Toml),
        Err(ConfigError::DepthLimitExceeded { limit: 64 })
    );

    // 低深度边界（例如 3 层与 limit=2，直接由 DepthBudgetDeserializer 拦截）。
    let mid_toml = "a = [[[1]]]\n";
    let shallow_loader = ConfigLoader::new().with_max_depth(2).unwrap();
    assert_eq!(
        shallow_loader.parse_value(mid_toml, ConfigFormat::Toml),
        Err(ConfigError::DepthLimitExceeded { limit: 2 })
    );
    assert_eq!(
        shallow_loader.parse::<BTreeMap<String, ConfigValue>>(mid_toml, ConfigFormat::Toml),
        Err(ConfigError::DepthLimitExceeded { limit: 2 })
    );

    // 日期标量与 `$__toml_private_datetime` 普通用户键不混淆。
    let text = "[metadata]\n\"$__toml_private_datetime\" = \"literal\"\ncreated = 2024-02-29T01:02:03Z\nhex = 0x7fff_ffff_ffff_ffff\nratio = inf\n";
    let value = parse_value(text, ConfigFormat::Toml).unwrap();
    assert_eq!(
        value
            .get("metadata.$__toml_private_datetime")
            .and_then(ConfigValue::as_str),
        Some("literal")
    );
    assert_eq!(
        value.get("metadata.created").and_then(ConfigValue::as_str),
        Some("2024-02-29T01:02:03Z")
    );
    assert_eq!(
        value.get("metadata.hex").and_then(ConfigValue::as_i64),
        Some(i64::MAX)
    );
    assert!(
        value
            .get("metadata.ratio")
            .and_then(ConfigValue::as_f64)
            .unwrap()
            .is_infinite()
    );

    // 整数超 i64 范围报告 ValueOutOfRange。
    assert_eq!(
        parse_value("count = 9223372036854775808\n", ConfigFormat::Toml),
        Err(ConfigError::ValueOutOfRange {
            key: String::from("count"),
        })
    );

    let typed: AppConfig = parse(
        "[server]\nhost = \"localhost\"\nport = 8080\ntls = true\n",
        ConfigFormat::Toml,
    )
    .unwrap();
    assert_eq!(typed.server.port, 8080);
}

#[cfg(feature = "yaml")]
#[test]
fn yaml_depth_512_alias_bomb_duplicates_and_out_of_range() {
    assert_eq!(
        ConfigFormat::from_path("app.yaml").unwrap(),
        ConfigFormat::Yaml
    );
    assert_eq!(
        ConfigFormat::from_path("app.YML").unwrap(),
        ConfigFormat::Yaml
    );
    assert_eq!(ConfigFormat::Yaml.as_str(), "yaml");

    // 512 层恶意嵌套 YAML 流式序列：无类型与强类型均应返回 DepthLimitExceeded。
    let deep_yaml = format!("{}0{}", "[".repeat(512), "]".repeat(512));
    let loader = ConfigLoader::new();
    assert_eq!(
        loader.parse_value(&deep_yaml, ConfigFormat::Yaml),
        Err(ConfigError::DepthLimitExceeded { limit: 64 })
    );
    assert_eq!(
        loader.parse::<ConfigValue>(&deep_yaml, ConfigFormat::Yaml),
        Err(ConfigError::DepthLimitExceeded { limit: 64 })
    );

    // 整数超 i64 范围经 &Cell 旁路槽精准报告键名而不泄露数值。
    let err = parse_value("count: 9223372036854775808\n", ConfigFormat::Yaml).unwrap_err();
    assert_eq!(
        err,
        ConfigError::ValueOutOfRange {
            key: String::from("count"),
        }
    );
    assert!(!err.to_string().contains("9223372036854775808"));

    // 重复键与别名炸弹拒绝。
    assert_eq!(
        parse_value("a: 1\na: 2\n", ConfigFormat::Yaml),
        Err(ConfigError::DuplicateKey {
            key: String::from("a"),
        })
    );
    let bomb = "a: &a [1,1,1,1,1,1,1,1,1]\n\
                b: &b [*a,*a,*a,*a,*a,*a,*a,*a,*a]\n\
                c: &c [*b,*b,*b,*b,*b,*b,*b,*b,*b]\n\
                d: &d [*c,*c,*c,*c,*c,*c,*c,*c,*c]\n\
                e: &e [*d,*d,*d,*d,*d,*d,*d,*d,*d]\n\
                f: [*e,*e,*e,*e,*e,*e,*e,*e,*e]\n";
    assert!(parse_value(bomb, ConfigFormat::Yaml).is_err());

    let typed: AppConfig = parse(
        "server:\n  host: localhost\n  port: 8080\n  tls: true\n",
        ConfigFormat::Yaml,
    )
    .unwrap();
    assert_eq!(typed.server.port, 8080);
}

#[cfg(feature = "ini")]
#[test]
fn ini_sections_duplicates_depth_and_lenient_typing() {
    assert_eq!(
        ConfigFormat::from_path("app.ini").unwrap(),
        ConfigFormat::Ini
    );
    assert_eq!(
        ConfigFormat::from_path("app.cfg").unwrap(),
        ConfigFormat::Ini
    );
    assert_eq!(
        ConfigFormat::from_path("app.conf").unwrap(),
        ConfigFormat::Ini
    );
    assert_eq!(ConfigFormat::Ini.as_str(), "ini");

    let text = "top = 1\n[server]\nhost = localhost\nport = 8080\ntls = true\n";
    let value = parse_value(text, ConfigFormat::Ini).unwrap();
    assert_eq!(value.get("top").and_then(ConfigValue::as_str), Some("1"));
    assert_eq!(
        value.get("server.port").and_then(ConfigValue::as_str),
        Some("8080")
    );

    let typed: AppConfig = parse(text, ConfigFormat::Ini).unwrap();
    assert_eq!(typed.server.port, 8080);
    assert!(typed.server.tls);

    assert_eq!(
        parse_value("[server]\nport = 1\nport = 2\n", ConfigFormat::Ini),
        Err(ConfigError::DuplicateKey {
            key: String::from("port"),
        })
    );
    assert_eq!(
        ConfigLoader::new()
            .with_max_depth(1)
            .unwrap()
            .parse_value("[server]\nport = 8080\n", ConfigFormat::Ini),
        Err(ConfigError::DepthLimitExceeded { limit: 1 })
    );
}

#[cfg(feature = "async")]
mod async_tests {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    use axutils_config::{
        ConfigError, ConfigFormat, ConfigLoader, ConfigValue, load_as_async, load_async,
        load_value_as_async, load_value_async,
    };

    use crate::{AppConfig, TempConfigFile};

    #[tokio::test]
    async fn async_loading_reuses_axutils_fs_strips_bom_and_supports_concurrency() {
        let json_file = TempConfigFile::new(
            "async.json",
            b"\xEF\xBB\xBF{\"server\":{\"host\":\"localhost\",\"port\":8080,\"tls\":true}}",
        );
        let env_file =
            TempConfigFile::new("async.env", b"HOST=localhost\nGREETING=\"hi ${HOST}\"\n");

        let loader = ConfigLoader::new();
        let (json_res, env_res) = tokio::join!(
            loader.load_value_async(json_file.path()),
            loader.load_value_async(env_file.path()),
        );
        assert_eq!(
            json_res
                .unwrap()
                .get("server.port")
                .and_then(ConfigValue::as_i64),
            Some(8080)
        );
        assert_eq!(
            env_res
                .unwrap()
                .get("GREETING")
                .and_then(ConfigValue::as_str),
            Some("hi localhost")
        );

        let typed: AppConfig = load_async(json_file.path()).await.unwrap();
        assert_eq!(typed.server.port, 8080);

        let val = load_value_async(json_file.path()).await.unwrap();
        assert_eq!(
            val.get("server.host").and_then(ConfigValue::as_str),
            Some("localhost")
        );

        let txt = TempConfigFile::new(
            "async-override.txt",
            br#"{"server":{"host":"a","port":1,"tls":false}}"#,
        );
        let v = load_value_as_async(txt.path(), ConfigFormat::Json)
            .await
            .unwrap();
        assert_eq!(v.get("server.port").and_then(ConfigValue::as_i64), Some(1));
        let t: AppConfig = load_as_async(txt.path(), ConfigFormat::Json).await.unwrap();
        assert_eq!(t.server.port, 1);
    }

    #[test]
    fn async_load_without_runtime_returns_runtime_required() {
        let mut fut = pin!(load_value_async("missing.json"));
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(
            fut.as_mut().poll(&mut cx),
            Poll::Ready(Err(ConfigError::RuntimeRequired))
        );
    }
}

#[cfg(feature = "tracing")]
#[test]
fn tracing_emits_redacted_events_without_leaking_paths_or_values() {
    use std::sync::{Arc, Mutex};
    use tracing::{
        Event, Level, Metadata, Subscriber, callsite,
        field::{Field, Visit},
        metadata::LevelFilter,
        span,
        subscriber::{self, Interest},
    };

    #[derive(Clone, Debug)]
    struct Captured {
        level: Level,
        fields: BTreeMap<String, String>,
    }

    struct Collector<'a>(&'a mut BTreeMap<String, String>);
    impl Visit for Collector<'_> {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().to_owned(), value.to_owned());
        }
        fn record_u64(&mut self, field: &Field, value: u64) {
            self.0.insert(field.name().to_owned(), value.to_string());
        }
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }
    }

    struct Sub(Arc<Mutex<Vec<Captured>>>);
    impl Subscriber for Sub {
        fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
            Interest::always()
        }
        fn max_level_hint(&self) -> Option<LevelFilter> {
            Some(LevelFilter::TRACE)
        }
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }
        fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
        fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
        fn event(&self, event: &Event<'_>) {
            let mut fields = BTreeMap::new();
            event.record(&mut Collector(&mut fields));
            self.0.lock().unwrap().push(Captured {
                level: *event.metadata().level(),
                fields,
            });
        }
        fn enter(&self, _: &span::Id) {}
        fn exit(&self, _: &span::Id) {}
    }

    let events = Arc::new(Mutex::new(Vec::new()));
    let secret = "top-secret-password-value";
    let bad_file = TempConfigFile::new(
        "secret-file-name.json",
        format!(r#"{{"pw":"{secret}", bad}}"#),
    );

    // 持有第二个 Dispatch 使 tracing-core 退出 `has_just_one` 快路径，
    // 防止其他无订阅者的并行测试线程首次注册同一 callsite 时将其缓存为 `Interest::never()`。
    let _multi_dispatch_guard = tracing::Dispatch::new(Sub(Arc::new(Mutex::new(Vec::new()))));
    subscriber::with_default(Sub(Arc::clone(&events)), || {
        callsite::rebuild_interest_cache();
        let _ = load_value(bad_file.path());
    });

    let captured = events.lock().unwrap();
    assert!(captured.len() >= 2);
    assert!(captured.iter().any(|e| e.level == Level::WARN
        && e.fields.get("error_code").map(String::as_str) == Some("config_parse")));
    for event in captured.iter() {
        for value in event.fields.values() {
            assert!(!value.contains(secret));
            assert!(!value.contains("secret-file-name"));
        }
    }
}

#[test]
fn config_error_is_redacted_and_implements_error_meta() {
    let secret_path = PathBuf::from("/private/tenant-secret/app.json");
    let cases = [
        (
            ConfigError::Io {
                path: secret_path.clone(),
                kind: io::ErrorKind::TimedOut,
            },
            ErrorCategory::Timeout,
            "config_io",
            true,
        ),
        (
            ConfigError::FileTooLarge {
                path: secret_path.clone(),
                limit: 1024,
            },
            ErrorCategory::InvalidInput,
            "config_file_too_large",
            false,
        ),
        (
            ConfigError::ExpandedValueTooLarge { limit: 1024 },
            ErrorCategory::InvalidInput,
            "config_expanded_value_too_large",
            false,
        ),
        (
            ConfigError::NotUtf8 { path: secret_path },
            ErrorCategory::Codec,
            "config_not_utf8",
            false,
        ),
        (
            ConfigError::UnknownExtension,
            ErrorCategory::Config,
            "config_unknown_extension",
            false,
        ),
        (
            ConfigError::FormatNotEnabled {
                extension: String::from("yaml"),
            },
            ErrorCategory::Config,
            "config_format_not_enabled",
            false,
        ),
        (
            ConfigError::Parse {
                format: "json",
                line: Some(2),
                column: Some(3),
            },
            ErrorCategory::Codec,
            "config_parse",
            false,
        ),
        (
            ConfigError::DepthLimitExceeded { limit: 64 },
            ErrorCategory::InvalidInput,
            "config_depth_limit_exceeded",
            false,
        ),
        (
            ConfigError::DuplicateKey {
                key: String::from("port"),
            },
            ErrorCategory::Conflict,
            "config_duplicate_key",
            false,
        ),
        (
            ConfigError::UndefinedVariable {
                key: String::from("TOKEN"),
                line: 4,
            },
            ErrorCategory::Config,
            "config_undefined_variable",
            false,
        ),
        (
            ConfigError::ValueOutOfRange {
                key: String::from("count"),
            },
            ErrorCategory::InvalidInput,
            "config_value_out_of_range",
            false,
        ),
        (
            ConfigError::TypeMismatch {
                key: String::from("enabled"),
                expected: "bool",
            },
            ErrorCategory::InvalidInput,
            "config_type_mismatch",
            false,
        ),
        (
            ConfigError::InvalidLimit,
            ErrorCategory::InvalidInput,
            "config_invalid_limit",
            false,
        ),
        (
            ConfigError::RuntimeRequired,
            ErrorCategory::Config,
            "config_runtime_required",
            false,
        ),
    ];

    for (error, category, code, retryable) in cases {
        assert_eq!(error.category(), category);
        assert_eq!(error.error_code(), code);
        assert_eq!(error.is_retryable(), retryable);
        assert!(error.source().is_none());
        let rendered = format!("{error} {error:?}");
        assert!(!rendered.contains("tenant-secret"));
        assert!(!rendered.contains("/private/"));
    }
}

#[test]
fn depth_budget_and_lenient_de_cover_full_serde_type_matrix() {
    #[derive(Debug, Deserialize, PartialEq)]
    struct UnitTag;

    #[derive(Debug, Deserialize, PartialEq)]
    struct NewtypePort(u16);

    #[derive(Debug, Deserialize, PartialEq)]
    struct PairTuple(i32, f32);

    #[derive(Debug, Deserialize, PartialEq)]
    enum Mode {
        Simple,
        Wrapped(u32),
        Coords(i8, u8),
        Detailed { label: String, count: i16 },
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct FullMatrix {
        b: bool,
        i8v: i8,
        i16v: i16,
        i32v: i32,
        i64v: i64,
        u8v: u8,
        u16v: u16,
        u32v: u32,
        u64v: u64,
        f32v: f32,
        f64v: f64,
        ch: char,
        text: String,
        opt_some: Option<i32>,
        opt_none: Option<i32>,
        unit_val: (),
        unit_tag: UnitTag,
        nt: NewtypePort,
        tup: (i32, bool),
        tstruct: PairTuple,
        seq: Vec<u16>,
        map: BTreeMap<String, i32>,
        e_unit: Mode,
        e_newtype: Mode,
        e_tuple: Mode,
        e_struct: Mode,
    }

    let json = r#"{
        "b": true,
        "i8v": -8,
        "i16v": -16,
        "i32v": -32,
        "i64v": -64,
        "u8v": 8,
        "u16v": 16,
        "u32v": 32,
        "u64v": 64,
        "f32v": 1.5,
        "f64v": 2.25,
        "ch": "A",
        "text": "hello",
        "opt_some": 7,
        "opt_none": null,
        "unit_val": null,
        "unit_tag": null,
        "nt": 8080,
        "tup": [1, false],
        "tstruct": [9, 3.5],
        "seq": [1, 2, 3],
        "map": {"k": 42},
        "e_unit": "Simple",
        "e_newtype": {"Wrapped": 99},
        "e_tuple": {"Coords": [-1, 2]},
        "e_struct": {"Detailed": {"label": "ok", "count": 5}}
    }"#;

    let parsed: FullMatrix = parse(json, ConfigFormat::Json).unwrap();
    assert_eq!(parsed.nt, NewtypePort(8080));
    assert_eq!(parsed.e_unit, Mode::Simple);
    assert_eq!(parsed.e_newtype, Mode::Wrapped(99));
    assert_eq!(parsed.e_tuple, Mode::Coords(-1, 2));
    assert_eq!(
        parsed.e_struct,
        Mode::Detailed {
            label: String::from("ok"),
            count: 5,
        }
    );

    // 验证枚举负载内部超深嵌套同样被 DepthBudgetDeserializer 拦截。
    let deep_enum = r#"{"Detailed": {"label": "x", "count": 1}}"#;
    assert_eq!(
        ConfigLoader::new()
            .with_max_depth(1)
            .unwrap()
            .parse::<Mode>(deep_enum, ConfigFormat::Json),
        Err(ConfigError::DepthLimitExceeded { limit: 1 })
    );

    // 覆盖 ValueDeserializer（.env）的全部宽松标量、char、Option、newtype、enum 与错误路径。
    #[derive(Debug, Deserialize, PartialEq)]
    enum Level {
        Low,
        High,
    }
    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(deny_unknown_fields)]
    struct LenientEnv {
        b: bool,
        i8v: i8,
        i16v: i16,
        i32v: i32,
        i64v: i64,
        i128v: i128,
        u8v: u8,
        u16v: u16,
        u32v: u32,
        u64v: u64,
        u128v: u128,
        f32v: f32,
        f64v: f64,
        ch: char,
        nt: NewtypePort,
        opt: Option<u8>,
        level: Level,
    }
    let env_text = "\
b=true
i8v=-1
i16v=-2
i32v=-3
i64v=-4
i128v=-5
u8v=1
u16v=2
u32v=3
u64v=4
u128v=5
f32v=1.5
f64v=2.5
ch=Z
nt=443
opt=9
level=High
";
    let env_cfg: LenientEnv = parse(env_text, ConfigFormat::Env).unwrap();
    assert_eq!(env_cfg.nt, NewtypePort(443));
    assert_eq!(env_cfg.opt, Some(9));
    assert_eq!(env_cfg.level, Level::High);

    // 缺失字段、未知字段、非法 char 与非单元枚举报错。
    assert!(matches!(
        parse::<LenientEnv>("b=true\n", ConfigFormat::Env),
        Err(ConfigError::TypeMismatch {
            expected: "a present value",
            ..
        })
    ));
    assert!(matches!(
        parse::<LenientEnv>(&format!("{env_text}extra=1\n"), ConfigFormat::Env),
        Err(ConfigError::TypeMismatch { key, expected: "a known field" }) if key == "extra"
    ));
    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct CharOnly {
        ch: char,
    }
    assert_eq!(
        parse::<CharOnly>("ch=ab\n", ConfigFormat::Env).unwrap_err(),
        ConfigError::TypeMismatch {
            key: String::from("ch"),
            expected: "char",
        }
    );
    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct EnumPayload {
        mode: Mode,
    }
    assert!(matches!(
        parse::<EnumPayload>("mode=Wrapped\n", ConfigFormat::Env),
        Err(ConfigError::TypeMismatch {
            expected: "a unit enum variant",
            ..
        })
    ));

    // ConfigValue 全变体 kind / accessor / Deserialize / 显式栈 Drop 覆盖。
    let sample_val: ConfigValue =
        serde_json::from_str(r#"{"n":null,"b":true,"i":-1,"u":2,"f":1.5,"s":"x","a":[1,[2,3]]}"#)
            .unwrap();
    assert_eq!(sample_val.get("n").unwrap().kind(), "null");
    assert_eq!(sample_val.get("b").unwrap().kind(), "bool");
    assert_eq!(sample_val.get("i").unwrap().kind(), "integer");
    assert_eq!(sample_val.get("f").unwrap().kind(), "float");
    assert_eq!(sample_val.get("s").unwrap().kind(), "string");
    assert_eq!(sample_val.get("a").unwrap().kind(), "array");
    assert_eq!(sample_val.get("a").unwrap().as_array().unwrap().len(), 2);
    assert!(sample_val.get("s").unwrap().as_bool().is_none());
    assert!(sample_val.get("s").unwrap().as_i64().is_none());
    assert!(sample_val.get("s").unwrap().as_f64().is_none());
    assert!(sample_val.get("i").unwrap().as_str().is_none());
    assert!(sample_val.get("i").unwrap().as_array().is_none());
    assert!(sample_val.get("i").unwrap().as_table().is_none());
    assert!(serde_json::from_str::<ConfigValue>(r#"{"a":1,"a":2}"#).is_err());

    // `.env` 全转义与异常分支覆盖。
    let escaped = "ESC=\"\\r\\t\\\\\\\"\\$\\q\"\r\nEMPTY=\rSINGLE='raw'\r";
    let env_val = parse_value(escaped, ConfigFormat::Env).unwrap();
    assert_eq!(
        env_val.get("ESC").and_then(ConfigValue::as_str),
        Some("\r\t\\\"$\\q")
    );
    assert_eq!(env_val.get("EMPTY").and_then(ConfigValue::as_str), Some(""));
    assert_eq!(
        env_val.get("SINGLE").and_then(ConfigValue::as_str),
        Some("raw")
    );
    for bad in [
        "1BAD=1\n",
        "A='unterminated",
        "A=\"unterminated",
        "A=\"${BAD-NAME}\"\n",
        "A=\"${UNCLOSED\"\n",
        "A='ok' trailing\n",
    ] {
        assert!(matches!(
            parse_value(bad, ConfigFormat::Env),
            Err(ConfigError::Parse { format: "env", .. })
        ));
    }

    // JSON 畸形语法分支覆盖。
    for bad_json in ["[1,]", r#"{"a":1,}"#, "[0 1]", r#"{"a" 1}"#, "{1:2}", ""] {
        assert!(matches!(
            parse_value(bad_json, ConfigFormat::Json),
            Err(ConfigError::Parse { format: "json", .. })
        ));
    }

    // 有类型 JSON Map 键（Newtype / Enum / u16 / i32 / bool / char）正常反序列化与重复键拦截回归测试。
    #[derive(Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
    struct NewtypeKey(String);

    #[derive(Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
    enum EnumKey {
        Alpha,
        Beta,
    }

    let nt_map: BTreeMap<NewtypeKey, i32> =
        parse(r#"{"k1": 1, "k2": 2}"#, ConfigFormat::Json).unwrap();
    assert_eq!(nt_map.get(&NewtypeKey(String::from("k1"))), Some(&1));
    assert_eq!(
        parse::<BTreeMap<NewtypeKey, i32>>(r#"{"k1": 1, "k1": 2}"#, ConfigFormat::Json),
        Err(ConfigError::DuplicateKey {
            key: String::from("k1"),
        })
    );

    let enum_map: BTreeMap<EnumKey, i32> =
        parse(r#"{"Alpha": 10, "Beta": 20}"#, ConfigFormat::Json).unwrap();
    assert_eq!(enum_map.get(&EnumKey::Alpha), Some(&10));
    assert_eq!(
        parse::<BTreeMap<EnumKey, i32>>(r#"{"Alpha": 10, "Alpha": 20}"#, ConfigFormat::Json),
        Err(ConfigError::DuplicateKey {
            key: String::from("Alpha"),
        })
    );

    let port_map: BTreeMap<u16, String> =
        parse(r#"{"80": "http", "443": "https"}"#, ConfigFormat::Json).unwrap();
    assert_eq!(port_map.get(&443).map(String::as_str), Some("https"));
    assert_eq!(
        parse::<BTreeMap<u16, String>>(r#"{"80": "a", "80": "b"}"#, ConfigFormat::Json),
        Err(ConfigError::DuplicateKey {
            key: String::from("80"),
        })
    );

    let i32_map: BTreeMap<i32, String> = parse(r#"{"-1": "neg"}"#, ConfigFormat::Json).unwrap();
    assert_eq!(i32_map.get(&-1).map(String::as_str), Some("neg"));
    let bool_map: BTreeMap<bool, String> = parse(r#"{"true": "yes"}"#, ConfigFormat::Json).unwrap();
    assert_eq!(bool_map.get(&true).map(String::as_str), Some("yes"));
    let char_map: BTreeMap<char, i32> = parse(r#"{"x": 7}"#, ConfigFormat::Json).unwrap();
    assert_eq!(char_map.get(&'x'), Some(&7));
}

#[cfg(all(feature = "toml", feature = "ini", feature = "yaml"))]
#[test]
fn extra_backend_edge_cases_cover_error_and_scalar_paths() {
    // TOML 负数、八进制、二进制、大数解析错误、普通指数溢出与语法错误。
    let val = parse_value(
        "neg = -42\noct = 0o17\nbin = 0b1010\narr = [1, 2]\n",
        ConfigFormat::Toml,
    )
    .unwrap();
    assert_eq!(val.get("neg").and_then(ConfigValue::as_i64), Some(-42));
    assert_eq!(val.get("oct").and_then(ConfigValue::as_i64), Some(15));
    assert_eq!(val.get("bin").and_then(ConfigValue::as_i64), Some(10));
    assert_eq!(
        val.get("arr")
            .and_then(ConfigValue::as_array)
            .unwrap()
            .len(),
        2
    );
    assert!(matches!(
        parse_value("x = 1e999\n", ConfigFormat::Toml),
        Err(ConfigError::Parse { format: "toml", .. })
    ));
    assert!(matches!(
        parse_value(
            "x = 340282366920938463463374607431768211456\n",
            ConfigFormat::Toml
        ),
        Err(ConfigError::Parse { format: "toml", .. })
    ));

    // INI 顶层重复键、重复 section 与语法错误。
    assert_eq!(
        parse_value("k = 1\nk = 2\n", ConfigFormat::Ini),
        Err(ConfigError::DuplicateKey {
            key: String::from("k"),
        })
    );
    assert!(matches!(
        parse_value("[broken\nk = 1\n", ConfigFormat::Ini),
        Err(ConfigError::Parse { format: "ini", .. })
    ));

    // YAML 空映射、标量集合、语法错误与非有限浮点拒绝。
    let y = parse_value(
        "n: null\nb: true\nf: 1.5\na: [1, 2]\nm: {}\n",
        ConfigFormat::Yaml,
    )
    .unwrap();
    assert_eq!(y.get("n"), Some(&ConfigValue::Null));
    assert_eq!(y.get("b").and_then(ConfigValue::as_bool), Some(true));
    assert_eq!(y.get("f").and_then(ConfigValue::as_f64), Some(1.5));
    assert!(matches!(
        parse_value("a: .inf\n", ConfigFormat::Yaml),
        Err(ConfigError::Parse { format: "yaml", .. })
    ));
    assert!(matches!(
        parse_value("a: [\n", ConfigFormat::Yaml),
        Err(ConfigError::Parse { format: "yaml", .. })
    ));
}

#[test]
fn config_value_merge_deserialize_path_and_load_optional() {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct DbCfg {
        host: String,
        port: u16,
        pool: u32,
    }
    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct AppCfg {
        name: String,
        db: DbCfg,
    }

    let loader = ConfigLoader::new();
    let mut base = loader
        .parse_value(
            r#"{"name":"app","db":{"host":"localhost","port":5432,"pool":8}}"#,
            ConfigFormat::Json,
        )
        .unwrap();
    let overlay = loader
        .parse_value(r#"{"db":{"port":6432,"pool":16}}"#, ConfigFormat::Json)
        .unwrap();
    base.merge(overlay, 16).unwrap();

    let app: AppCfg = loader.deserialize_value(&base).unwrap();
    assert_eq!(
        app,
        AppCfg {
            name: "app".to_owned(),
            db: DbCfg {
                host: "localhost".to_owned(),
                port: 6432,
                pool: 16,
            },
        }
    );

    let db: Option<DbCfg> = loader.deserialize_path(&base, "db").unwrap();
    assert_eq!(db.unwrap().port, 6432);
    assert_eq!(
        loader.deserialize_path::<DbCfg>(&base, "missing").unwrap(),
        None
    );

    // 深度上限校验（含原子性无脏写与校验 `self` 既有未覆盖深分支）。
    let mut shallow = loader
        .parse_value(r#"{"a":{"b":1},"keep":true}"#, ConfigFormat::Json)
        .unwrap();
    let before_err = shallow.clone();
    let deeper = loader
        .parse_value(r#"{"keep":false,"a":{"c":{"d":2}}}"#, ConfigFormat::Json)
        .unwrap();
    assert_eq!(
        shallow.merge(deeper, 2),
        Err(ConfigError::DepthLimitExceeded { limit: 2 })
    );
    assert_eq!(shallow, before_err, "深度超限时不应留下部分修改脏状态");

    let mut untouched_deep = loader
        .parse_value(r#"{"deep":{"l2":{"l3":1}},"x":1}"#, ConfigFormat::Json)
        .unwrap();
    let unrelated_overlay = loader
        .parse_value(r#"{"x":2}"#, ConfigFormat::Json)
        .unwrap();
    assert_eq!(
        untouched_deep.merge(unrelated_overlay, 2),
        Err(ConfigError::DepthLimitExceeded { limit: 2 })
    );
    assert_eq!(
        shallow.merge(ConfigValue::Null, 0),
        Err(ConfigError::InvalidLimit)
    );

    // load_optional / load_value_optional：不存在返 Ok(None)，存在正常加载，非法扩展名报错。
    let tmp_base = option_env!("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let missing = tmp_base.join("axutils_config_definitely_missing_410.json");
    assert_eq!(loader.load_value_optional(&missing).unwrap(), None);
    assert_eq!(loader.load_optional::<AppCfg>(&missing).unwrap(), None);

    let bad_ext = tmp_base.join("axutils_config_bad_ext_410.unknownext");
    assert!(loader.load_value_optional(&bad_ext).is_err());

    let existing = TempConfigFile::new("opt.json", r#"{"host":"127.0.0.1","port":3306,"pool":4}"#);
    let loaded: Option<DbCfg> = loader.load_optional(existing.path()).unwrap();
    assert_eq!(loaded.unwrap().port, 3306);
    assert!(
        loader
            .load_value_optional(existing.path())
            .unwrap()
            .is_some()
    );
}

#[cfg(feature = "async")]
#[test]
fn load_optional_async_works() {
    use tokio::runtime::Builder;

    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Simple {
        port: u16,
    }

    let rt = Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let loader = ConfigLoader::new();
        let tmp_base = option_env!("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let missing = tmp_base.join("axutils_config_missing_async_410.json");
        assert_eq!(
            loader.load_value_optional_async(&missing).await.unwrap(),
            None
        );
        assert_eq!(
            loader
                .load_optional_async::<Simple>(&missing)
                .await
                .unwrap(),
            None
        );

        let existing = TempConfigFile::new("opt_async.json", r#"{"port":8080}"#);
        assert_eq!(
            loader
                .load_optional_async::<Simple>(existing.path())
                .await
                .unwrap(),
            Some(Simple { port: 8080 })
        );
        assert!(
            loader
                .load_value_optional_async(existing.path())
                .await
                .unwrap()
                .is_some()
        );
    });
}
