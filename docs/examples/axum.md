# Axum HTTP/1 服务示例（`axutils::axum`）

`axutils::axum` 提供类型安全的 `AxumApp`、真实挂载安全限额 Layer 的 `AxumConfig` 与
`AxumServerBuilder`、以及支持 `drain_timeout` 排空上限的 `AxumServer`。

- 未启用 `axum-tower-http` / `axum-tower` 时，对应的限体、超时与并发限制 setter 在编译期隐藏，
  避免“配置了限额但静默失效”。
- 启用 `axum-tower-http` 后可挂载 RequestId、超时、请求体上限、`catch-panic` 与全私有字段的
  `AxumCorsConfig`。
- 同时启用 `tracing` 时，只要调用 `.with_request_id()`（或 `.with_http_trace()`），最外层会自动以
  `target = "axutils::axum"`、`ERROR` 级别的 `http_request` Span 包裹整条请求链路，仅记录
  `request_id` 字段，使 `catch_panic`、业务 `tracing::error!/warn!/info!` 及 `sqlx::query`
  等下游日志自动携带同一 `request_id`：
  - 在 `EnvFilter` 设为 `error` 或 `error,sqlx::query=debug` 时依然生效，且默认 `FmtSpan::NONE`
    下不会输出多余空日志；若全局默认级别为 `off`，需显式放行 `axutils::axum=error`。
  - 在 handler 内通过 `tokio::spawn` 创建脱离当前请求的异步任务时，需显式调用
    `tracing::Instrument::in_current_span` 继承当前请求的 `request_id` 上下文。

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
