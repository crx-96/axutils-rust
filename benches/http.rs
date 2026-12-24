//! HTTP 领域热路径基准骨架（覆盖 Header 构造、请求构建及异步完成缓存命中路径）。

use std::hint::black_box;
use std::time::Duration;

use axutils::http::{HttpHeaders, HttpMethod, HttpRequest};
use criterion::{Criterion, criterion_group, criterion_main};

/// 基准：校验并覆盖写入/追加 HTTP Header 集合。
fn bench_http_headers(c: &mut Criterion) {
    let mut group = c.benchmark_group("http/headers");

    group.bench_function("set_overwrite_8", |b| {
        b.iter(|| {
            let mut headers = HttpHeaders::with_capacity(8);
            headers
                .set(black_box("content-type"), black_box("application/json"))
                .expect("valid header");
            headers
                .set(black_box("accept"), black_box("application/json"))
                .expect("valid header");
            headers
                .set(black_box("x-request-id"), black_box("req-0001"))
                .expect("valid header");
            headers
                .set(black_box("x-trace-id"), black_box("trace-0001"))
                .expect("valid header");
            headers
                .set(black_box("x-request-id"), black_box("req-0002"))
                .expect("valid header");
            headers
                .set(
                    black_box("content-type"),
                    black_box("application/json; charset=utf-8"),
                )
                .expect("valid header");
            headers
                .set(black_box("cache-control"), black_box("no-cache"))
                .expect("valid header");
            headers
                .set(black_box("x-client"), black_box("axutils-bench"))
                .expect("valid header");
            black_box(headers)
        });
    });

    group.bench_function("append_16", |b| {
        b.iter(|| {
            let mut headers = HttpHeaders::with_capacity(16);
            for index in 0..16u8 {
                let name = if index % 2 == 0 {
                    "x-custom-tag"
                } else {
                    "x-extra-meta"
                };
                headers
                    .append(black_box(name), black_box("value-payload-12345"))
                    .expect("valid header");
            }
            black_box(headers)
        });
    });

    group.finish();
}

/// 基准：构造并克隆带 Header 与超时的 HTTP 请求对象。
fn bench_http_request(c: &mut Criterion) {
    let mut group = c.benchmark_group("http/request");

    group.bench_function("build_and_clone", |b| {
        b.iter(|| {
            let request = HttpRequest::new(
                HttpMethod::Get,
                black_box("https://example.invalid/api/v1/items?page=1&limit=20"),
            )
            .expect("valid request")
            .with_header("accept", "application/json")
            .expect("valid header")
            .with_header("x-request-id", "bench-req-001")
            .expect("valid header")
            .with_timeout(Duration::from_secs(5))
            .expect("valid timeout");
            black_box(request.clone())
        });
    });

    group.finish();
}

/// 基准（需 `http-async`）：单次 loopback 预热后重复命中 `CompletedCache` 内存快路径。
#[cfg(feature = "http-async")]
fn bench_http_async_completed_cache(c: &mut Criterion) {
    use std::sync::Arc;

    use axutils::http::{DeduplicationPolicy, HttpClient, HttpConfig};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        runtime::Builder,
        sync::Notify,
    };

    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let (url, shutdown, server_handle) = runtime.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let shutdown = Arc::new(Notify::new());
        let shutdown_task = Arc::clone(&shutdown);
        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_task.notified() => break,
                    accepted = listener.accept() => {
                        let Ok((mut socket, _)) = accepted else { break };
                        let mut buf = [0u8; 1024];
                        let _ = socket.read(&mut buf).await;
                        let response = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                        let _ = socket.write_all(response).await;
                    }
                }
            }
        });
        (format!("http://{addr}/cache-hit"), shutdown, handle)
    });

    let policy =
        DeduplicationPolicy::with_completed_ttl(Duration::from_secs(60), 64, 128, 64 * 1024)
            .expect("valid policy");
    let client = HttpClient::new(HttpConfig::default()).expect("http client");
    let request = HttpRequest::new(HttpMethod::Get, &url)
        .expect("valid request")
        .with_header("accept", "text/plain")
        .expect("valid header")
        .with_deduplication_policy(policy);

    // 预热一次写入 CompletedCache，使基准聚焦锁、键哈希与缓存命中响应克隆开销。
    runtime.block_on(async {
        let warm = client
            .execute_async(request.clone())
            .await
            .expect("warm response");
        assert_eq!(warm.status(), 200);
    });

    let mut group = c.benchmark_group("http/async_cache");
    group.bench_function("completed_cache_hit", |b| {
        b.to_async(&runtime).iter(|| async {
            let response = client
                .execute_async(black_box(request.clone()))
                .await
                .expect("cached response");
            black_box(response)
        });
    });
    group.finish();

    shutdown.notify_one();
    let _ = runtime.block_on(server_handle);
}

#[cfg(feature = "http-async")]
criterion_group!(
    benches,
    bench_http_headers,
    bench_http_request,
    bench_http_async_completed_cache
);

#[cfg(not(feature = "http-async"))]
criterion_group!(benches, bench_http_headers, bench_http_request);

criterion_main!(benches);
