//! Redis 领域热路径基准（覆盖本地单机/集群配置校验、自研零后台线程同步池 `CommandSpec` 往返及单锁堆失效队列去重入队）。

use std::hint::black_box;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use axutils::redis::{RedisClient, RedisConfig};
use criterion::{Criterion, criterion_group, criterion_main};

/// 基准：本地单机/集群配置 URL 与预算边界校验（纯内存操作）。
fn bench_redis_config(c: &mut Criterion) {
    let mut group = c.benchmark_group("redis/local");

    group.bench_function("config_single_parse", |b| {
        b.iter(|| {
            let config = RedisConfig::single(black_box("redis://127.0.0.1:6379/0"))
                .expect("valid redis config");
            black_box(config)
        });
    });

    group.bench_function("config_single_with_limits", |b| {
        b.iter(|| {
            let config = RedisConfig::single(black_box("redis://127.0.0.1:6379/0"))
                .expect("valid redis config")
                .with_max_key_bytes(black_box(4096))
                .expect("valid max_key_bytes")
                .with_max_value_bytes(black_box(4 * 1024 * 1024))
                .expect("valid max_value_bytes")
                .with_max_batch_items(black_box(512))
                .expect("valid max_batch_items");
            black_box(config)
        });
    });

    #[cfg(feature = "redis-cluster")]
    group.bench_function("config_cluster_3_nodes", |b| {
        b.iter(|| {
            let config = RedisConfig::cluster(black_box([
                "redis://127.0.0.1:7001/0",
                "redis://127.0.0.1:7002/0",
                "redis://127.0.0.1:7003/0",
            ]))
            .expect("valid cluster config");
            black_box(config)
        });
    });

    group.finish();
}

/// 基准：自研零后台线程同步连接池配合 `CommandSpec` `ping()` 回环往返热路径。
fn bench_redis_sync_pool(c: &mut Criterion) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback resp");
    let addr = listener.local_addr().expect("resp addr");
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !worker_stop.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            if worker_stop.load(Ordering::Acquire) {
                break;
            }
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            let Ok(reader_stream) = stream.try_clone() else {
                continue;
            };
            let mut reader = BufReader::new(reader_stream);
            let mut line = String::new();
            while !worker_stop.load(Ordering::Acquire) {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => continue,
                }
                // 消费 RESP2 数组参数字节并直接回复 `+PONG\r\n`。
                if let Some(count_str) = line.trim_end().strip_prefix('*')
                    && let Ok(count) = count_str.parse::<usize>()
                {
                    for _ in 0..count {
                        line.clear();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        if let Some(len_str) = line.trim_end().strip_prefix('$')
                            && let Ok(len) = len_str.parse::<usize>()
                        {
                            let mut skip = vec![0u8; len + 2];
                            if reader.read_exact(&mut skip).is_err() {
                                break;
                            }
                        }
                    }
                }
                if stream.write_all(b"+PONG\r\n").is_err() {
                    break;
                }
            }
        }
    });

    let url = format!("redis://{addr}/0");
    let client = RedisClient::new(
        RedisConfig::single(&url)
            .expect("valid redis config")
            .with_pool_size(1)
            .expect("pool size"),
    )
    .expect("sync redis client");

    // 预热首次 TCP 建连，聚焦稳态 checkout/命令编码/解码/归还开销。
    client.ping().expect("warmup ping");

    let mut group = c.benchmark_group("redis/sync_pool");
    group.bench_function("ping_roundtrip", |b| {
        b.iter(|| {
            client.ping().expect("ping");
            black_box(())
        });
    });
    group.finish();

    drop(client);
    stop.store(true, Ordering::Release);
    let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(100));
    let _ = handle.join();
}

/// 基准（需 `redis-invalidation`）：复用单个 `AsyncRedisClient` 的单锁 `HashMap + BinaryHeap` 失效队列去重入队热路径。
#[cfg(feature = "redis-invalidation")]
fn bench_redis_invalidation_enqueue(c: &mut Criterion) {
    use axutils::redis::{AsyncRedisClient, RedisInvalidationConfig, RedisInvalidationQueue};

    let client = AsyncRedisClient::new(
        RedisConfig::single("redis://127.0.0.1:6379/0").expect("valid redis config"),
    )
    .expect("lazy async redis client");
    let config = RedisInvalidationConfig::new(256, 32, 8 * 1024, Duration::from_secs(1))
        .expect("valid invalidation config")
        .with_retry_delays([Duration::from_millis(50)])
        .expect("valid retry delays");
    let queue = RedisInvalidationQueue::new(client, config);

    let keys: Vec<String> = (0..64)
        .map(|idx| format!("cache:entity:{idx:04}"))
        .collect();

    let mut group = c.benchmark_group("redis/invalidation");
    group.bench_function("enqueue_dedup_64_keys", |b| {
        b.iter(|| {
            // 在无 Tokio runtime 上下文中反复刷新同一批 64 键，隔离去重与最小堆调度开销。
            let report = queue.enqueue(black_box(keys.iter().cloned()));
            black_box(report)
        });
    });
    group.finish();
}

#[cfg(feature = "redis-invalidation")]
criterion_group!(
    benches,
    bench_redis_config,
    bench_redis_sync_pool,
    bench_redis_invalidation_enqueue
);

#[cfg(not(feature = "redis-invalidation"))]
criterion_group!(benches, bench_redis_config, bench_redis_sync_pool);

criterion_main!(benches);
