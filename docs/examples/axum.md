# Axum HTTP/1 服务示例（`axutils::axum`）

`axutils::axum` 提供类型安全的 `AxumApp`、真实挂载安全限额 Layer 的 `AxumConfig` 与
`AxumServerBuilder`、以及支持 `drain_timeout` 排空上限的 `AxumServer`。

- 未启用 `axum-tower-http` / `axum-tower` 时，对应的限体、超时与并发限制 setter 在编译期隐藏，
  避免“配置了限额但静默失效”。
- 启用 `axum-tower-http` 后可挂载 RequestId、超时、请求体上限、`catch-panic` 与全私有字段的
  `AxumCorsConfig`。

## 组装应用、真实挂载限额与优雅排空配置

<!-- axutils-example: features=[axum-tower, axum-tower-http, tracing] deps=[axum:http1, tokio:rt-multi-thread, tokio:macros, tokio:time] -->

```rust
use std::time::Duration;

use axutils::axum::{AxumApp, AxumConfig, AxumCorsConfig, TimeoutStatus};

fn main() {
    let config = AxumConfig::new()
        .with_drain_timeout(Duration::from_secs(10))
        .unwrap()
        .with_max_body_bytes(2 * 1024 * 1024)
        .unwrap()
        .with_service_timeout(Duration::from_secs(15))
        .unwrap()
        .with_timeout_status(TimeoutStatus::GatewayTimeout)
        .with_max_concurrency(512)
        .unwrap();

    let server = AxumApp::new()
        .route("/health", axum::routing::get(|| async { "ok" }))
        .into_server_builder()
        .unwrap()
        .config(config)
        .with_request_id()
        .with_catch_panic()
        .with_cors(AxumCorsConfig::new())
        .with_http_trace()
        .build()
        .unwrap();

    let handle = server.shutdown_handle();
    let _ = handle;
    // 在 Tokio 运行时中调用：let outcome = server.serve_addr(addr).await?;
}
```

## 编译期隐藏未启用 feature 的限额 setter

<!-- axutils-example: features=[axum] mode=[compile_fail] expect="with_max_body_bytes" -->

```rust
use axutils::axum::AxumConfig;

fn main() {
    let _ = AxumConfig::new().with_max_body_bytes(1024);
}
```
