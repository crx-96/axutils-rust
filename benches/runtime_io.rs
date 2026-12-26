//! Runtime 与 I/O 域热路径基准（覆盖双缓冲流式 `transfer`、`time` 静态模板、`config` 显式栈解析、`rt::TaskGroup`、`Scheduler` 与 `SqliteClient`）。

use std::convert::Infallible;
use std::env;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::process;
use std::time::Duration;

use axutils::fs::{self as axfs, FsChunkProcessor, FsTransferOptions};
use axutils::time::{DateTimeTemplate, UnixTimestamp};
use criterion::{Criterion, criterion_group, criterion_main};

/// 基准临时文件清理守卫，确保退出或 panic 时回收创建的临时文件。
struct BenchTempFiles {
    /// 待清理的临时文件路径列表。
    paths: Vec<PathBuf>,
}

impl Drop for BenchTempFiles {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_file(path);
        }
    }
}

/// 双缓冲透传块处理器，隔离稳态零重分配流式传输开销。
struct IdentityProcessor;

impl FsChunkProcessor for IdentityProcessor {
    type Error = Infallible;

    fn process(&mut self, input: &[u8], output: &mut Vec<u8>) -> Result<(), Self::Error> {
        output.extend_from_slice(input);
        Ok(())
    }
}

/// 基准（默认可用）：受限文件读取与双缓冲零重分配流式 `transfer` / `copy_file_with`（64 KiB）。
fn bench_fs_sync(c: &mut Criterion) {
    let pid = process::id();
    let src_path = env::temp_dir().join(format!("axutils-bench-src-{pid}.bin"));
    let dst_path = env::temp_dir().join(format!("axutils-bench-dst-{pid}.bin"));
    let payload = vec![0x55u8; 64 * 1024];
    axfs::write(&src_path, &payload).expect("write bench source");
    let _cleanup = BenchTempFiles {
        paths: vec![src_path.clone(), dst_path.clone()],
    };

    let mut group = c.benchmark_group("runtime_io/fs_sync");
    group.bench_function("read_bytes_64k", |b| {
        b.iter(|| {
            let data = axfs::read_bytes(black_box(&src_path), 128 * 1024).expect("read bytes");
            black_box(data)
        });
    });
    group.bench_function("copy_file_with_64k", |b| {
        b.iter(|| {
            let stats = axfs::copy_file_with(
                black_box(&src_path),
                black_box(&dst_path),
                FsTransferOptions::default(),
                IdentityProcessor,
            )
            .expect("copy_file_with");
            black_box(stats)
        });
    });
    group.bench_function("transfer_double_buffer_64k", |b| {
        let mut sink = Vec::with_capacity(payload.len());
        b.iter(|| {
            let mut src = black_box(payload.as_slice());
            sink.clear();
            let stats = axfs::transfer(
                &mut src,
                &mut sink,
                FsTransferOptions::default(),
                IdentityProcessor,
            )
            .expect("transfer");
            black_box(stats)
        });
    });
    group.finish();
}

/// 基准（默认可用）：具名 `UnixTimestamp` 采样与 `const` 静态模板编译/校验开销。
fn bench_time_const_template(c: &mut Criterion) {
    let mut group = c.benchmark_group("runtime_io/time");
    group.bench_function("unix_timestamp_from_duration", |b| {
        b.iter(|| {
            let ts =
                UnixTimestamp::from_duration(black_box(Duration::new(1_735_000_000, 123_456_789)));
            black_box(ts)
        });
    });
    group.bench_function("template_compile_rfc3339", |b| {
        b.iter(|| {
            let tpl = DateTimeTemplate::compile(black_box("yyyy-MM-dd'T'HH:mm:ss.SSSXXX"))
                .expect("compile template");
            black_box(tpl)
        });
    });
    group.bench_function("const_static_template_check", |b| {
        b.iter(|| black_box(DateTimeTemplate::RFC3339_MILLIS.requires_offset()));
    });
    group.finish();
}

/// 基准（需 `config`）：显式栈 JSON 无类型值树解析。
#[cfg(feature = "config")]
fn bench_config_explicit_stack(c: &mut Criterion) {
    use axutils::config::{self, ConfigFormat};

    let sample = r#"{"app":{"name":"axutils","port":8080,"tags":["a","b","c"],"nested":{"enabled":true,"ratio":0.75,"items":[1,2,3,4,5]}}}"#;
    let mut group = c.benchmark_group("runtime_io/config");
    group.bench_function("parse_json_value_explicit_stack", |b| {
        b.iter(|| {
            let val = config::parse_value(black_box(sample), ConfigFormat::Json)
                .expect("parse json value");
            black_box(val)
        });
    });
    group.finish();
}

/// 基准（需 `task-group`）：`axutils::rt::TaskGroup` 批量登记与协作关闭。
#[cfg(feature = "task-group")]
fn bench_rt_task_group(c: &mut Criterion) {
    use axutils::rt::TaskGroup;
    use tokio::runtime::Builder;

    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let mut group = c.benchmark_group("runtime_io/task_group");
    group.bench_function("spawn_16_tasks", |b| {
        b.to_async(&runtime).iter(|| async {
            let group_handle = TaskGroup::new();
            let mut handles = Vec::with_capacity(16);
            for value in 0..16usize {
                let join = group_handle
                    .spawn(async move { black_box(value) })
                    .expect("spawn task");
                handles.push(join);
            }
            for join in handles {
                let _ = join.await;
            }
            group_handle
                .shutdown(Duration::from_secs(1))
                .await
                .expect("shutdown task group");
        });
    });
    group.finish();
}

/// 基准（需 `scheduler`）：调度器任务注册与立即取消（测量 `runtime::Id` 缓存与注册表开销）。
#[cfg(feature = "scheduler")]
fn bench_scheduler_register_cancel(c: &mut Criterion) {
    use axutils::scheduler::{Scheduler, SchedulerConfig, TaskSchedule};
    use tokio::runtime::Builder;

    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let scheduler = Scheduler::new(SchedulerConfig::default()).expect("scheduler");

    let mut group = c.benchmark_group("runtime_io/scheduler");
    group.bench_function("register_and_cancel", |b| {
        b.to_async(&runtime).iter(|| async {
            let id = scheduler
                .register(TaskSchedule::once(Duration::from_secs(60)), || async {})
                .expect("register task");
            let canceled = scheduler.cancel(id);
            black_box(canceled)
        });
    });
    group.finish();
    scheduler.shutdown();
}

/// 基准（需 `sql-sqlite`）：强类型 `SqliteClient` 有界 `fetch_all` 收集路径。
#[cfg(feature = "sql-sqlite")]
fn bench_sql_sqlite_query(c: &mut Criterion) {
    use axutils::sql::{SqlConfig, SqliteClient};
    use tokio::runtime::Builder;

    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let client = runtime.block_on(async {
        let client =
            SqliteClient::connect(SqlConfig::new("sqlite::memory:").expect("sqlite config"))
                .await
                .expect("sqlite connect");
        client
            .execute(client.query("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT)"))
            .await
            .expect("create table");
        for idx in 0..32i64 {
            client
                .execute(
                    client
                        .query("INSERT INTO items (id, name) VALUES (?, ?)")
                        .bind(idx)
                        .bind(format!("item-{idx}")),
                )
                .await
                .expect("insert row");
        }
        client
    });

    let mut group = c.benchmark_group("runtime_io/sql_sqlite");
    group.bench_function("fetch_all_32_rows", |b| {
        b.to_async(&runtime).iter(|| async {
            let rows = client
                .fetch_all(client.query("SELECT id, name FROM items ORDER BY id"))
                .await
                .expect("fetch rows");
            black_box(rows)
        });
    });
    group.finish();

    let _ = runtime.block_on(client.close());
}

/// 聚合所有已启用 feature 对应的 Runtime 与 I/O 基准分组。
fn bench_runtime_io(c: &mut Criterion) {
    bench_fs_sync(c);
    bench_time_const_template(c);
    #[cfg(feature = "config")]
    bench_config_explicit_stack(c);
    #[cfg(feature = "task-group")]
    bench_rt_task_group(c);
    #[cfg(feature = "scheduler")]
    bench_scheduler_register_cancel(c);
    #[cfg(feature = "sql-sqlite")]
    bench_sql_sqlite_query(c);
}

criterion_group!(benches, bench_runtime_io);
criterion_main!(benches);
