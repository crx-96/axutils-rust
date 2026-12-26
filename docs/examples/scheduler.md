# 定时任务调度器 (`axutils::scheduler`)

`axutils::scheduler`（由 `scheduler` feature 启用）基于 `axutils::rt` 与 `jiff`（含
`tzdb-bundle-always`）及关闭默认 `chrono` 的 `croner` 构建，支持 `Once`、`Interval` 与
6 段秒级 `Cron` 调度，零 `chrono` / `chrono-tz` 依赖。

## 注册一次性与 Cron 任务并优雅关闭

<!-- axutils-example: features=[scheduler] deps=[tokio:rt, tokio:time] -->
```rust
use std::time::Duration;

use axutils::scheduler::{Scheduler, SchedulerConfig, SchedulerError, TaskSchedule};
use tokio::runtime::Builder;

fn main() -> Result<(), SchedulerError> {
    let runtime = Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("build tokio runtime");

    runtime.block_on(async {
        let scheduler = Scheduler::new(SchedulerConfig::new(32)?)?;
        let once_id =
            scheduler.register(TaskSchedule::once(Duration::from_secs(60)), || async {})?;
        let cron_id = scheduler.register(
            TaskSchedule::cron("0 0 9 * * *", "Asia/Shanghai"),
            || async {},
        )?;

        assert!(scheduler.cancel(once_id));
        assert!(!scheduler.cancel(once_id));
        assert!(scheduler.cancel(cron_id));
        assert!(scheduler.shutdown_graceful(Duration::from_secs(1)).await);
        Ok(())
    })
}
```
