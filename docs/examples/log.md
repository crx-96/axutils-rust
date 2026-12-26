# 结构化日志 (`axutils::log`)

`axutils::log`（由 `log` feature 启用）基于 `tracing`、`tracing-subscriber` 与
`tracing-appender` 提供非阻塞控制台与滚动文件日志初始化。

4.0 移除了空壳 `LogUtils` 与不可逆裸 `OnceLock`：
- 通过 `LogConfig::build_dispatch()` 构建局部作用域 `tracing::Dispatch`，便于单进程并行测试完全隔离；
- 通过 `init_global(config)` 安装进程级全局 subscriber，并返回 `#[must_use] LogGuard` 保证退出前刷盘；
- `LogError` 实现 `axutils::error::ErrorMeta`，`Display`/`Debug`/`source()` 全链路脱敏。

## 局部作用域 Dispatch 与过滤指令

<!-- axutils-example: features=[log] -->
```rust
use axutils::log::{LogConfig, LogError, LogFileConfig, LogLevel, LogRotation};

fn main() -> Result<(), LogError> {
    let config = LogConfig::new()
        .with_level(LogLevel::Info)
        .with_directives("axutils=debug,rustls=off")
        .with_stdout(false)
        .with_file(LogFileConfig::new("target/tmp/app.log").with_rotation(LogRotation::Daily));

    let (_dispatch, guard) = config.build_dispatch()?;
    assert_eq!(guard.worker_count(), 1);
    drop(guard);
    Ok(())
}
```

## 进程级全局初始化

<!-- axutils-example: features=[log] -->
```rust
use axutils::log::{LogConfig, LogError, LogLevel, init_global};

fn main() -> Result<(), LogError> {
    let guard = init_global(LogConfig::new().with_level(LogLevel::Info))?;
    drop(guard);
    Ok(())
}
```
