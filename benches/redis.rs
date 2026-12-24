//! Redis 领域热路径基准骨架（覆盖本地单机/集群配置校验及失效队列去重入队，避免在循环内重复创建 r2d2 线程池）。

use std::hint::black_box;

use axutils::redis::RedisConfig;
use criterion::{Criterion, criterion_group, criterion_main};

/// 基准：本地单机配置 URL 与预算边界校验（纯内存操作，不创建连接池或后台线程）。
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

/// 基准（需 `redis-invalidation`）：复用单个客户端的有界失效队列按键去重入队热路径。
#[cfg(feature = "redis-invalidation")]
fn bench_redis_invalidation_enqueue(c: &mut Criterion) {
    use std::time::Duration;

    use axutils::redis::{RedisClient, RedisInvalidationConfig, RedisInvalidationQueue};

    // 客户端仅在基准外初始化一次，避免高频迭代反复触发 r2d2 后台线程池创建。
    let client = RedisClient::new(
        RedisConfig::single("redis://127.0.0.1:6379/0").expect("valid redis config"),
    )
    .expect("lazy redis client");
    let queue = RedisInvalidationQueue::new(
        client,
        RedisInvalidationConfig {
            capacity: 256,
            batch_items: 32,
            batch_bytes: 8 * 1024,
            io_timeout: Duration::from_secs(1),
            retry_delays: vec![Duration::from_millis(50)],
        },
    )
    .expect("valid queue");

    let keys: Vec<String> = (0..64)
        .map(|idx| format!("cache:entity:{idx:04}"))
        .collect();

    let mut group = c.benchmark_group("redis/invalidation");
    group.bench_function("enqueue_dedup_64_keys", |b| {
        b.iter(|| {
            // 在无 Tokio runtime 上下文中反复刷新同一批 64 键，隔离 Pending 映射去重与容量统计开销。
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
    bench_redis_invalidation_enqueue
);

#[cfg(not(feature = "redis-invalidation"))]
criterion_group!(benches, bench_redis_config);

criterion_main!(benches);
