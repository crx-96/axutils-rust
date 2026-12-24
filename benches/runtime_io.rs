//! Runtime 与 I/O 域热路径基准骨架（覆盖同步 FS 读写/流式拷贝、TokioTaskGroup、Scheduler 与 SQLite 查询）。

use std::convert::Infallible;
use std::env;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::process;

use axutils::{
    fs::{FsChunkProcessor, FsTransferOptions},
    utils::FsUtils,
};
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

/// 透传块处理器，隔离流式复制过程中的缓冲区分配开销。
struct IdentityProcessor;

impl FsChunkProcessor for IdentityProcessor {
    type Error = Infallible;

    fn process(&mut self, chunk: Vec<u8>) -> Result<Vec<u8>, Self::Error> {
        Ok(chunk)
    }
}

/// 基准（默认可用）：受限文件读取与按块流式复制（64 KiB）。
fn bench_fs_sync(c: &mut Criterion) {
    let pid = process::id();
    let src_path = env::temp_dir().join(format!("axutils-bench-src-{pid}.bin"));
    let dst_path = env::temp_dir().join(format!("axutils-bench-dst-{pid}.bin"));
    let payload = vec![0x55u8; 64 * 1024];
    FsUtils::write(&src_path, &payload).expect("write bench source");
    let _cleanup = BenchTempFiles {
        paths: vec![src_path.clone(), dst_path.clone()],
    };

    let mut group = c.benchmark_group("runtime_io/fs_sync");
    group.bench_function("read_bytes_64k", |b| {
        b.iter(|| {
            let data = FsUtils::read_bytes(black_box(&src_path), 128 * 1024).expect("read bytes");
            black_box(data)
        });
    });
    group.bench_function("copy_file_with_64k", |b| {
        b.iter(|| {
            let stats = FsUtils::copy_file_with(
                black_box(&src_path),
                black_box(&dst_path),
                FsTransferOptions::default(),
                IdentityProcessor,
            )
            .expect("copy_file_with");
            black_box(stats)
        });
    });
    group.finish();
}

/// 基准（需 `task-group`）：`TokioTaskGroup` 批量登记与等待任务。
#[cfg(feature = "task-group")]
fn bench_tokio_task_group(c: &mut Criterion) {
    use std::time::Duration;

    use axutils::tokio::TokioTaskGroup;
    use tokio::runtime::Builder;

    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let mut group = c.benchmark_group("runtime_io/task_group");
    group.bench_function("spawn_16_tasks", |b| {
        b.to_async(&runtime).iter(|| async {
            let group_handle = TokioTaskGroup::new();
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

/// 基准（需 `scheduler`）：调度器任务注册与立即取消（测量 ID 分配与注册表开销）。
#[cfg(feature = "scheduler")]
fn bench_scheduler_register_cancel(c: &mut Criterion) {
    use std::time::Duration;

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
            let canceled = scheduler.cancel(id).expect("cancel task");
            black_box(canceled)
        });
    });
    group.finish();
    let _ = scheduler.shutdown();
}

/// 基准（需 `sqlx-sqlite`）：内存 SQLite `fetch_all_async` 有界收集路径。
#[cfg(feature = "sqlx-sqlite")]
fn bench_sqlx_sqlite_query(c: &mut Criterion) {
    use axutils::sqlx::{SqlxClient, SqlxConfig};
    use tokio::runtime::Builder;

    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let client = runtime.block_on(async {
        let client =
            SqlxClient::connect(SqlxConfig::new("sqlite::memory:").expect("sqlite config"))
                .await
                .expect("sqlite connect");
        client
            .execute_async(client.query("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT)"))
            .await
            .expect("create table");
        for idx in 0..32i64 {
            client
                .execute_async(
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

    let mut group = c.benchmark_group("runtime_io/sqlx_sqlite");
    group.bench_function("fetch_all_32_rows", |b| {
        b.to_async(&runtime).iter(|| async {
            let rows = client
                .fetch_all_async(client.query("SELECT id, name FROM items ORDER BY id"))
                .await
                .expect("fetch rows");
            black_box(rows)
        });
    });
    group.finish();

    let _ = runtime.block_on(client.close_async());
}

/// 聚合所有已启用 feature 对应的 Runtime 与 I/O 基准分组。
fn bench_runtime_io(c: &mut Criterion) {
    bench_fs_sync(c);
    #[cfg(feature = "task-group")]
    bench_tokio_task_group(c);
    #[cfg(feature = "scheduler")]
    bench_scheduler_register_cancel(c);
    #[cfg(feature = "sqlx-sqlite")]
    bench_sqlx_sqlite_query(c);
}

criterion_group!(benches, bench_runtime_io);
criterion_main!(benches);
