# Tokio 运行时、任务守卫与任务组 (`axutils::rt`)

4.0 废除了 `TokioUtils` 空壳并移除 `futures-timer`，仅依赖最小 `tokio` 特性
（`rt`、`rt-multi-thread`、`sync`、`time`）；可选 `task-group` 启用协作式 `TaskGroup`，
`rt` 门面默认开启 `signal` 跨平台关闭信号支持。

## Runtime 构建、超时与 `TaskGuard`

<!-- axutils-example: features=[rt] -->
```rust
use std::time::Duration;

use axutils::rt::{RtConfig, RtError, RuntimeFlavor, run, spawn_with_guard, with_timeout};

fn main() -> Result<(), RtError> {
    let config = RtConfig::new().with_flavor(RuntimeFlavor::CurrentThread);
    let value = run(&config, async {
        let guard = spawn_with_guard(std::future::pending::<()>())?;
        assert!(!guard.is_finished());
        let ok = with_timeout(Duration::from_secs(1), async { 42 }).await?;
        drop(guard);
        Ok::<_, RtError>(ok)
    })??;
    assert_eq!(value, 42);
    Ok(())
}
```

## 协作式 `TaskGroup` 线性化关闭

<!-- axutils-example: features=[task-group] -->
```rust
use std::time::Duration;

use axutils::rt::{RtConfig, RtError, TaskGroup, run};

fn main() -> Result<(), RtError> {
    run(&RtConfig::new(), async {
        let group = TaskGroup::new();
        let token = group.cancellation_token();
        group.spawn(async move {
            token.cancelled().await;
        })?;
        group.shutdown(Duration::from_secs(1)).await
    })?
}
```
