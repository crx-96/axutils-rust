//! `axutils-log` 集成测试套件：单进程覆盖过滤、并发隔离、异步滚动刷盘与脱敏错误契约。

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use axutils_core::error::{ErrorCategory, ErrorMeta};
use axutils_log::{LogConfig, LogError, LogFileConfig, LogLevel, LogRotation, init_global};
use tracing::dispatcher;
use tracing_subscriber::fmt::writer::MakeWriter;

const EVENT_SENTINEL: &str = "AXUTILS_LOG_EVENT_SENTINEL";
const TRACE_SENTINEL: &str = "AXUTILS_LOG_TRACE_SENTINEL";
const DEBUG_SENTINEL: &str = "AXUTILS_LOG_DEBUG_SENTINEL";
const INFO_SENTINEL: &str = "AXUTILS_LOG_INFO_SENTINEL";
const WARN_SENTINEL: &str = "AXUTILS_LOG_WARN_SENTINEL";
const ERROR_SENTINEL: &str = "AXUTILS_LOG_ERROR_SENTINEL";
const PATH_SENTINEL: &str = "AXUTILS_LOG_PATH_SENTINEL";
const INVALID_FILTER_SENTINEL: &str = "axutils::http=not-a-level";

static TEST_DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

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

fn capture_with_config(config: &LogConfig, action: impl FnOnce()) -> String {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let dispatch = config
        .build_dispatch_with_writer(Capture(Arc::clone(&buffer)))
        .expect("build scoped dispatch");
    dispatcher::with_default(&dispatch, action);
    let bytes = buffer.lock().expect("capture lock").clone();
    String::from_utf8(bytes).expect("UTF-8 captured output")
}

fn unique_temp_dir(name: &str) -> PathBuf {
    let id = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("axutils-log-it-{name}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("create temp dir");
    path
}

fn assert_rotation_filename(rotation: LogRotation, file_name: &str) {
    let suffix = file_name
        .strip_prefix("rotation.log.")
        .expect("rotation file preserves prefix");
    let expected_len = match rotation {
        LogRotation::Minutely => 16,
        LogRotation::Hourly => 13,
        LogRotation::Daily => 10,
        LogRotation::Never => unreachable!(),
    };
    assert_eq!(
        suffix.len(),
        expected_len,
        "unexpected rotation filename: {file_name}"
    );
    assert!(
        suffix.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 | 10 | 13 => byte == b'-',
            _ => byte.is_ascii_digit(),
        }),
        "unexpected rotation suffix: {suffix}"
    );
}

#[test]
fn scoped_dispatch_supports_levels_targets_and_selective_directives() {
    let output = capture_with_config(&LogConfig::new().with_level(LogLevel::Trace), || {
        tracing::trace!(target: "axutils::log", "{TRACE_SENTINEL}");
        tracing::debug!(target: "axutils::log", "{DEBUG_SENTINEL}");
        tracing::info!(target: "axutils::log", "{INFO_SENTINEL}");
        tracing::warn!(target: "axutils::log", "{WARN_SENTINEL}");
        tracing::error!(target: "axutils::log", "{ERROR_SENTINEL}");
    });
    for sentinel in [
        TRACE_SENTINEL,
        DEBUG_SENTINEL,
        INFO_SENTINEL,
        WARN_SENTINEL,
        ERROR_SENTINEL,
    ] {
        assert_eq!(output.matches(sentinel).count(), 1, "missing {sentinel}");
    }
    assert!(!output.contains('\u{1b}'));

    let level_output = capture_with_config(&LogConfig::new().with_level(LogLevel::Error), || {
        tracing::info!(target: "axutils::test", "{INFO_SENTINEL}");
        tracing::error!(target: "axutils::test", "{ERROR_SENTINEL}");
    });
    assert!(!level_output.contains(INFO_SENTINEL));
    assert!(level_output.contains(ERROR_SENTINEL));

    let target_output = capture_with_config(
        &LogConfig::new()
            .with_level(LogLevel::Trace)
            .with_directives("  lettre = off, rustls = off  "),
        || {
            tracing::error!(target: "lettre::transport", "LETTRE_HIDDEN");
            tracing::error!(target: "rustls::client", "RUSTLS_HIDDEN");
            tracing::trace!(target: "axutils::test", "TARGET_VISIBLE");
        },
    );
    assert!(!target_output.contains("LETTRE_HIDDEN"));
    assert!(!target_output.contains("RUSTLS_HIDDEN"));
    assert_eq!(target_output.matches("TARGET_VISIBLE").count(), 1);

    let directive_output = capture_with_config(
        &LogConfig::new()
            .with_level(LogLevel::Error)
            .with_directives("axutils::http=info,tower_http=debug,sqlx::query=warn"),
        || {
            tracing::debug!(target: "tower_http::trace", "TOWER_DEBUG");
            tracing::info!(target: "axutils::http", "HTTP_INFO");
            tracing::debug!(target: "sqlx::query", "SQLX_DEBUG");
            tracing::info!(target: "axutils::other", "OTHER_INFO");
        },
    );
    assert!(directive_output.contains("TOWER_DEBUG"));
    assert!(directive_output.contains("HTTP_INFO"));
    assert!(!directive_output.contains("SQLX_DEBUG"));
    assert!(!directive_output.contains("OTHER_INFO"));

    let selective_output = capture_with_config(
        &LogConfig::new()
            .with_directives("off,axutils=info,axutils::http=debug,axutils::crypto=warn"),
        || {
            tracing::info!(target: "axutils::log", "SEL_LOG_INFO");
            tracing::debug!(target: "axutils::http::req", "SEL_HTTP_DEBUG");
            tracing::warn!(target: "axutils::crypto::aes", "SEL_CRYPTO_WARN");
            tracing::info!(target: "axutils::crypto::aes", "SEL_CRYPTO_INFO");
            tracing::error!(target: "tower_http::trace", "SEL_OTHER_ERR");
        },
    );
    assert!(selective_output.contains("SEL_LOG_INFO"));
    assert!(selective_output.contains("SEL_HTTP_DEBUG"));
    assert!(selective_output.contains("SEL_CRYPTO_WARN"));
    assert!(!selective_output.contains("SEL_CRYPTO_INFO"));
    assert!(!selective_output.contains("SEL_OTHER_ERR"));

    let replace_output = capture_with_config(
        &LogConfig::new()
            .with_level(LogLevel::Error)
            .with_directives("axutils::replace=trace")
            .with_directives("axutils::replace=warn"),
        || {
            tracing::warn!(target: "axutils::replace", "REPLACE_VISIBLE");
            tracing::info!(target: "axutils::replace", "REPLACE_HIDDEN");
        },
    );
    assert!(replace_output.contains("REPLACE_VISIBLE"));
    assert!(!replace_output.contains("REPLACE_HIDDEN"));

    let blank_output = capture_with_config(
        &LogConfig::new()
            .with_level(LogLevel::Error)
            .with_directives("axutils::blank=trace")
            .with_directives(" \t "),
        || {
            tracing::error!(target: "axutils::blank", "BLANK_VISIBLE");
            tracing::info!(target: "axutils::blank", "BLANK_HIDDEN");
        },
    );
    assert!(blank_output.contains("BLANK_VISIBLE"));
    assert!(!blank_output.contains("BLANK_HIDDEN"));
}

#[test]
fn scoped_dispatches_are_isolated_across_concurrent_threads() {
    let barrier = Arc::new(Barrier::new(4));
    let outputs = std::thread::scope(|scope| {
        let handles = (0..4)
            .map(|id| {
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    let config = LogConfig::new().with_level(if id % 2 == 0 {
                        LogLevel::Debug
                    } else {
                        LogLevel::Error
                    });
                    let marker = format!("THREAD_MARKER_{id}");
                    let output = capture_with_config(&config, || {
                        barrier.wait();
                        tracing::debug!(target: "axutils::parallel", "{marker}_DEBUG");
                        tracing::error!(target: "axutils::parallel", "{marker}_ERROR");
                    });
                    (id, marker, output)
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("thread join"))
            .collect::<Vec<_>>()
    });

    for (id, marker, output) in outputs {
        assert_eq!(output.matches(&format!("{marker}_ERROR")).count(), 1);
        if id % 2 == 0 {
            assert_eq!(output.matches(&format!("{marker}_DEBUG")).count(), 1);
        } else {
            assert!(!output.contains(&format!("{marker}_DEBUG")));
        }
        for other in 0..4 {
            if other != id {
                assert!(!output.contains(&format!("THREAD_MARKER_{other}")));
            }
        }
    }
}

#[test]
fn non_blocking_rolling_file_flushes_on_guard_drop() {
    let root = unique_temp_dir("file-never");
    let log_path = root.join("application.log");
    let config = LogConfig::new()
        .with_stdout(false)
        .with_file(LogFileConfig::new(&log_path).with_rotation(LogRotation::Never));
    let (dispatch, guard) = config.build_dispatch().expect("build file dispatch");
    assert_eq!(guard.worker_count(), 1);
    assert!(format!("{guard:?}").contains("worker_count: 1"));

    dispatcher::with_default(&dispatch, || {
        tracing::info!(target: "axutils::file", "{EVENT_SENTINEL}");
    });
    drop(dispatch);
    drop(guard);

    let contents = fs::read_to_string(&log_path).expect("read flushed log file");
    assert_eq!(contents.matches(EVENT_SENTINEL).count(), 1);
    assert!(!contents.contains('\u{1b}'));
    let _ = fs::remove_dir_all(root);

    for (label, rotation) in [
        ("minutely", LogRotation::Minutely),
        ("hourly", LogRotation::Hourly),
        ("daily", LogRotation::Daily),
    ] {
        let dir = unique_temp_dir(label);
        let path = dir.join("rotation.log");
        let file_cfg = LogFileConfig::new(&path).with_rotation(rotation);
        assert_eq!(file_cfg.rotation(), rotation);
        let cfg = LogConfig::new().with_stdout(false).with_file(file_cfg);
        let (dispatch, guard) = cfg.build_dispatch().expect("build rotation dispatch");
        dispatcher::with_default(&dispatch, || {
            tracing::info!(target: "axutils::rotation", "{EVENT_SENTINEL}");
        });
        drop(dispatch);
        drop(guard);

        let files = fs::read_dir(&dir)
            .expect("read rotation dir")
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_file())
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 1);
        let file_name = files[0].file_name().to_str().unwrap().to_owned();
        assert_rotation_filename(rotation, &file_name);
        let text = fs::read_to_string(files[0].path()).expect("read rotated file");
        assert_eq!(text.matches(EVENT_SENTINEL).count(), 1);
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn dual_output_constructs_two_non_blocking_workers() {
    let root = unique_temp_dir("dual");
    let log_path = root.join("dual.log");
    let config = LogConfig::new()
        .with_stdout(true)
        .with_file(LogFileConfig::new(&log_path).with_rotation(LogRotation::Never));
    let (dispatch, guard) = config.build_dispatch().expect("build dual dispatch");
    assert_eq!(guard.worker_count(), 2);
    dispatcher::with_default(&dispatch, || {
        tracing::info!(target: "axutils::dual", "{EVENT_SENTINEL}");
    });
    drop(dispatch);
    drop(guard);
    let contents = fs::read_to_string(&log_path).expect("read dual log file");
    assert_eq!(contents.matches(EVENT_SENTINEL).count(), 1);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn error_validation_redaction_and_error_meta_contracts_hold() {
    let no_output = LogConfig::new()
        .with_stdout(false)
        .build_dispatch()
        .unwrap_err();
    assert_eq!(no_output, LogError::InvalidConfig { field: "output" });
    assert_eq!(no_output.category(), ErrorCategory::Config);
    assert_eq!(no_output.error_code(), "log_invalid_config");
    assert!(!no_output.is_retryable());
    assert!(!no_output.is_timeout());

    let bad_filter = LogConfig::new()
        .with_directives(INVALID_FILTER_SENTINEL)
        .build_dispatch()
        .unwrap_err();
    assert_eq!(bad_filter, LogError::InvalidConfig { field: "filter" });
    assert!(!bad_filter.to_string().contains(INVALID_FILTER_SENTINEL));
    assert!(!format!("{bad_filter:?}").contains(INVALID_FILTER_SENTINEL));
    assert!(std::error::Error::source(&bad_filter).is_none());

    let empty_path = LogConfig::new()
        .with_stdout(false)
        .with_file(LogFileConfig::new(PathBuf::new()))
        .build_dispatch()
        .unwrap_err();
    assert_eq!(empty_path, LogError::InvalidPath);
    assert_eq!(empty_path.category(), ErrorCategory::InvalidInput);
    assert_eq!(empty_path.error_code(), "log_invalid_path");

    let root = unique_temp_dir("blocked");
    let blocked = root.join("blocked");
    fs::write(&blocked, b"not a dir").expect("write blocking file");
    let file_err = LogConfig::new()
        .with_stdout(false)
        .with_file(LogFileConfig::new(blocked.join(PATH_SENTINEL)))
        .build_dispatch()
        .unwrap_err();
    assert!(matches!(file_err, LogError::FileInit { .. }));
    assert_eq!(file_err.category(), ErrorCategory::Io);
    assert_eq!(file_err.error_code(), "log_file_init");
    assert!(!file_err.to_string().contains(PATH_SENTINEL));
    assert!(!format!("{file_err:?}").contains(PATH_SENTINEL));
    assert!(std::error::Error::source(&file_err).is_none());
    let _ = fs::remove_dir_all(root);

    let cfg = LogConfig::new()
        .with_file(LogFileConfig::new("/secret/tenant/app.log"))
        .with_directives("secret_target=debug");
    let debug = format!("{cfg:?}");
    assert!(!debug.contains("/secret/tenant/app.log"));
    assert!(!debug.contains("secret_target"));
    assert!(debug.contains("has_directives: true"));

    let conflict = LogError::GlobalSubscriberAlreadySet;
    assert_eq!(conflict.category(), ErrorCategory::Conflict);
    assert_eq!(conflict.error_code(), "log_global_already_set");
    assert!(conflict.to_string().contains("already installed"));
}

#[cfg(windows)]
#[test]
fn non_utf8_filename_is_rejected_without_side_effects() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    let invalid = OsString::from_wide(&[0xD800]);
    let err = LogConfig::new()
        .with_stdout(false)
        .with_file(LogFileConfig::new(PathBuf::from(invalid)))
        .build_dispatch()
        .unwrap_err();
    assert_eq!(err, LogError::InvalidPath);
}

#[test]
fn init_global_rejects_second_install_with_conflict_error() {
    let first = init_global(LogConfig::new().with_level(LogLevel::Info))
        .expect("first global install succeeds");
    let second = init_global(LogConfig::new().with_level(LogLevel::Debug));
    assert_eq!(second.unwrap_err(), LogError::GlobalSubscriberAlreadySet);
    let via_method = LogConfig::new().init_global();
    assert_eq!(
        via_method.unwrap_err(),
        LogError::GlobalSubscriberAlreadySet
    );
    drop(first);
}

#[test]
fn stream_format_options_env_directives_and_run_scoped_work() {
    use axutils_log::LogStream;
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex},
    };
    use tracing::dispatcher;

    let cfg = LogConfig::new()
        .with_level(LogLevel::Debug)
        .with_stream(LogStream::Stderr)
        .with_ansi(true)
        .with_thread_ids(true)
        .with_file_line(true);
    assert!(cfg.stdout());
    assert_eq!(cfg.stream(), LogStream::Stderr);
    assert!(cfg.ansi());
    assert!(cfg.thread_ids());
    assert!(cfg.file_line());
    assert_eq!(cfg.level(), LogLevel::Debug);
    assert!(cfg.file().is_none());

    // 未设置的环境变量保持原配置不变；非法变量名直接报错。
    let unchanged = cfg
        .clone()
        .with_env_directives("AXUTILS_LOG_NONEXISTENT_VAR_410")
        .unwrap();
    assert_eq!(unchanged.level(), LogLevel::Debug);
    assert_eq!(
        cfg.clone().with_env_directives("").unwrap_err(),
        LogError::InvalidConfig { field: "filter" }
    );
    assert_eq!(
        cfg.clone().with_env_directives("BAD=NAME").unwrap_err(),
        LogError::InvalidConfig { field: "filter" }
    );

    // build_dispatch_with_writer 确认线程 ID 与文件行号开关生效。
    let buffer = Arc::new(Mutex::new(Vec::<u8>::new()));
    let writer_buf = Arc::clone(&buffer);
    let dispatch = LogConfig::new()
        .with_level(LogLevel::Info)
        .with_thread_ids(true)
        .with_file_line(true)
        .build_dispatch_with_writer(move || {
            struct VecWriter(Arc<Mutex<Vec<u8>>>);
            impl Write for VecWriter {
                fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                    self.0.lock().unwrap().extend_from_slice(buf);
                    Ok(buf.len())
                }
                fn flush(&mut self) -> io::Result<()> {
                    Ok(())
                }
            }
            VecWriter(Arc::clone(&writer_buf))
        })
        .unwrap();
    dispatcher::with_default(&dispatch, || {
        tracing::info!("v410_format_check");
    });
    let output = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
    assert!(output.contains("v410_format_check"));
    assert!(output.contains("it.rs:"));

    // run_scoped 写入文件并保证退出后可靠刷盘。
    let root = unique_temp_dir("run_scoped");
    let log_path = root.join("scoped.log");
    let val = LogConfig::new()
        .with_stdout(false)
        .with_file(LogFileConfig::new(&log_path).with_rotation(LogRotation::Never))
        .run_scoped(|| {
            tracing::info!("run_scoped_flushed_event");
            123usize
        })
        .unwrap();
    assert_eq!(val, 123);
    let content = fs::read_to_string(&log_path).unwrap();
    assert!(content.contains("run_scoped_flushed_event"));
    let _ = fs::remove_dir_all(root);
}
