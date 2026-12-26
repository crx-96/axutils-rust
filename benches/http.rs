//! HTTP 领域热路径基准（覆盖 Header 构造、零拷贝请求克隆、同步链式构造器与异步 16 分片完成缓存命中）。

use std::hint::black_box;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use axutils::http::{HttpClient, HttpConfig, HttpHeaders, HttpMethod, HttpRequest};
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

/// 基准：构造并 O(1) 零拷贝克隆携带 `Bytes` 请求体的 HTTP 请求对象。
fn bench_http_request(c: &mut Criterion) {
    let mut group = c.benchmark_group("http/request");

    group.bench_function("build_and_clone_bytes", |b| {
        let payload = vec![0x5Au8; 4096];
        let request = HttpRequest::new(
            HttpMethod::Post,
            "https://example.invalid/api/v1/items?page=1&limit=20",
        )
        .expect("valid request")
        .with_header("accept", "application/json")
        .expect("valid header")
        .with_header("x-request-id", "bench-req-001")
        .expect("valid header")
        .with_body(payload)
        .expect("valid body")
        .with_timeout(Duration::from_secs(5))
        .expect("valid timeout");

        b.iter(|| black_box(black_box(&request).clone()));
    });

    group.finish();
}

/// 基准：同步 `HttpClient` 链式 `RequestBuilder` 经本地回环发送并零拷贝访问响应体。
fn bench_http_sync_builder(c: &mut Criterion) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !worker_stop.load(Ordering::Acquire) {
            let Ok((mut socket, _)) = listener.accept() else {
                break;
            };
            if worker_stop.load(Ordering::Acquire) {
                break;
            }
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf);
            let response = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            let _ = socket.write_all(response);
        }
    });

    let url = format!("http://{addr}/sync-builder");
    let client = HttpClient::new(HttpConfig::default()).expect("sync http client");

    let mut group = c.benchmark_group("http/sync_builder");
    group.bench_function("get_send_bytes", |b| {
        b.iter(|| {
            let resp = client
                .get(black_box(&url))
                .header("accept", "text/plain")
                .send()
                .expect("sync response");
            black_box(resp.bytes().len())
        });
    });
    group.finish();

    stop.store(true, Ordering::Release);
    let _ = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100));
    let _ = handle.join();
}

/// 基准（需 `http-async`）：`AsyncHttpClient` 链式构造器重复命中 16 分片 `CompletedCache` 快路径。
#[cfg(feature = "http-async")]
fn bench_http_async_completed_cache(c: &mut Criterion) {
    use axutils::http::{AsyncHttpClient, DeduplicationPolicy};
    use tokio::runtime::Builder;

    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let server_handle = thread::spawn(move || {
        while !worker_stop.load(Ordering::Acquire) {
            let Ok((mut socket, _)) = listener.accept() else {
                break;
            };
            if worker_stop.load(Ordering::Acquire) {
                break;
            }
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf);
            let response = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            let _ = socket.write_all(response);
        }
    });
    let url = format!("http://{addr}/cache-hit");

    let policy =
        DeduplicationPolicy::with_completed_ttl(Duration::from_secs(60), 64, 128, 64 * 1024)
            .expect("valid policy");
    let client = AsyncHttpClient::new(HttpConfig::default()).expect("async http client");

    // 预热一次写入 16 分片 CompletedCache，使基准聚焦锁分片、RandomState 哈希与 Bytes 零拷贝返回。
    runtime.block_on(async {
        let warm = client
            .get(&url)
            .header("accept", "text/plain")
            .deduplication_policy(policy)
            .send()
            .await
            .expect("warm response");
        assert_eq!(warm.status(), 200);
    });

    let mut group = c.benchmark_group("http/async_cache");
    group.bench_function("completed_cache_hit", |b| {
        b.to_async(&runtime).iter(|| async {
            let response = client
                .get(black_box(&url))
                .header("accept", "text/plain")
                .deduplication_policy(policy)
                .send()
                .await
                .expect("cached response");
            black_box(response)
        });
    });
    group.finish();

    stop.store(true, Ordering::Release);
    let _ = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100));
    let _ = server_handle.join();
}

#[cfg(feature = "http-async")]
criterion_group!(
    benches,
    bench_http_headers,
    bench_http_request,
    bench_http_sync_builder,
    bench_http_async_completed_cache
);

#[cfg(not(feature = "http-async"))]
criterion_group!(
    benches,
    bench_http_headers,
    bench_http_request,
    bench_http_sync_builder
);

criterion_main!(benches);
