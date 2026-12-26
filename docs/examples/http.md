# 受限 HTTP 客户端示例（`axutils::http`）

4.0 将同步 `HttpClient`（`http-sync`）与异步 `AsyncHttpClient`（`http-async`）彻底正交拆分
（`http-async` 零 `ureq` 依赖），请求/响应体统一使用 `bytes::Bytes` 零拷贝，提供链式
`RequestBuilder` 与 64 字节位图 `Copy` 的 `RetryPolicy`（内置指数退避 Jitter）。

## 构造同步客户端、重试策略与链式请求

<!-- axutils-example: features=[http-sync, http-json] deps=[serde:derive] -->

```rust
use std::time::Duration;

use axutils::http::{HttpClient, HttpConfig, RetryPolicy};
use serde::Serialize;

#[derive(Serialize)]
struct Payload<'a> {
    name: &'a str,
}

fn main() {
    let retry = RetryPolicy::new()
        .with_max_attempts(3)
        .unwrap()
        .with_backoff(Duration::from_millis(50), Duration::from_secs(1))
        .unwrap()
        .with_jitter_ratio(0.2)
        .unwrap();
    assert_eq!(retry.max_retries(), 2);

    let config = HttpConfig::builder()
        .base_url("https://api.example.com")
        .unwrap()
        .request_timeout(Duration::from_secs(10))
        .unwrap()
        .max_response_body_bytes(1024 * 1024)
        .unwrap()
        .build()
        .unwrap();

    let client = HttpClient::new(config).unwrap();
    let request = client
        .post("/v1/items")
        .json(&Payload { name: "widget" })
        .retry_policy(retry)
        .build()
        .unwrap();
    let _ = request;
    // 实际环境发送：let resp = client.execute(request)?; let body: MyResp = resp.json()?;
}
```

## 异步客户端（零 `ureq` 依赖）

<!-- axutils-example: features=[http-async] -->

```rust
use axutils::http::{AsyncHttpClient, HttpConfig};

fn main() {
    let client = AsyncHttpClient::new(HttpConfig::default()).unwrap();
    let req = client.get("https://example.com/health").build().unwrap();
    let _ = req;
    // 在 Tokio 运行时中调用：let resp = client.execute(req).await?;
}
```
