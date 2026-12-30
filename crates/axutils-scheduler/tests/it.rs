//! `axutils-scheduler` 单一集成测试，覆盖默认调度能力、`shutdown_graceful`、
//! `GlobalCell` 作用域隔离、`ErrorMeta` 全链路脱敏与 `tracing` 脱敏事件。

use std::{
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use axutils_core::error::{ErrorCategory, ErrorMeta};
use axutils_scheduler::{Scheduler, SchedulerConfig, SchedulerError, TaskId, TaskSchedule};
use tokio::{
    runtime::Builder as RuntimeBuilder,
    sync::{Barrier, Notify},
    task as tokio_task, time as tokio_time,
};

fn assert_send_sync<T: Send + Sync>() {}
fn assert_copy_hash<T: Copy + std::hash::Hash>() {}

#[test]
fn public_types_config_builder_and_error_meta_are_redacted() {
    assert_send_sync::<Scheduler>();
    assert_copy_hash::<TaskId>();

    let default_cfg = SchedulerConfig::default();
    assert_eq!(default_cfg.max_tasks(), 256);
    assert_eq!(SchedulerConfig::new(1).unwrap().max_tasks(), 1);
    assert_eq!(SchedulerConfig::new(4096).unwrap().max_tasks(), 4096);
    assert_eq!(
        SchedulerConfig::default()
            .with_max_tasks(64)
            .unwrap()
            .max_tasks(),
        64
    );
    assert_eq!(
        SchedulerConfig::new(0),
        Err(SchedulerError::InvalidConfig { field: "max_tasks" })
    );
    assert_eq!(
        SchedulerConfig::default().with_max_tasks(4097),
        Err(SchedulerError::InvalidConfig { field: "max_tasks" })
    );

    let errors = [
        (
            SchedulerError::InvalidConfig { field: "max_tasks" },
            ErrorCategory::Config,
            "scheduler_invalid_config",
            false,
            "invalid scheduler configuration: max_tasks",
        ),
        (
            SchedulerError::InvalidSchedule,
            ErrorCategory::InvalidInput,
            "scheduler_invalid_schedule",
            false,
            "invalid task schedule",
        ),
        (
            SchedulerError::InvalidCron,
            ErrorCategory::InvalidInput,
            "scheduler_invalid_cron",
            false,
            "invalid cron schedule",
        ),
        (
            SchedulerError::InvalidTimezone,
            ErrorCategory::InvalidInput,
            "scheduler_invalid_timezone",
            false,
            "invalid IANA timezone",
        ),
        (
            SchedulerError::RuntimeRequired,
            ErrorCategory::Unavailable,
            "scheduler_runtime_required",
            false,
            "a Tokio runtime with an enabled time driver is required",
        ),
        (
            SchedulerError::TaskLimitExceeded,
            ErrorCategory::RateLimited,
            "scheduler_task_limit_exceeded",
            true,
            "scheduler task limit exceeded",
        ),
        (
            SchedulerError::Shutdown,
            ErrorCategory::Unavailable,
            "scheduler_shutdown",
            false,
            "scheduler is shut down",
        ),
    ];

    for (error, category, code, retryable, display) in errors {
        assert_eq!(error.category(), category);
        assert_eq!(error.error_code(), code);
        assert_eq!(error.is_retryable(), retryable);
        assert!(!error.is_timeout());
        assert_eq!(error.to_string(), display);
        assert!(error.source().is_none());
    }

    let scheduler = Scheduler::new(default_cfg).unwrap();
    assert!(!format!("{scheduler:?}").is_empty());
}

#[test]
fn validation_precedes_runtime_and_redacts_cron_inputs() {
    let scheduler = Scheduler::new(SchedulerConfig::default()).unwrap();
    let called = Arc::new(AtomicBool::new(false));

    for schedule in [
        TaskSchedule::interval(Duration::ZERO),
        TaskSchedule::cron("0 0 0 * *", "UTC"),
        TaskSchedule::cron("0 0 0 * * * *", "UTC"),
        TaskSchedule::cron("@hourly", "UTC"),
        TaskSchedule::cron("0 0 0 L * *", "UTC"),
        TaskSchedule::cron("0 0 0 ? * *", "UTC"),
    ] {
        let marker = Arc::clone(&called);
        let error = scheduler
            .register(schedule, move || {
                marker.store(true, Ordering::SeqCst);
                async {}
            })
            .unwrap_err();
        assert!(matches!(
            error,
            SchedulerError::InvalidSchedule | SchedulerError::InvalidCron
        ));
        assert!(!format!("{error}").contains("@hourly"));
    }

    let tz_err = scheduler
        .register(TaskSchedule::cron("0 0 0 * * *", "SECRET/Zone"), || async {
        })
        .unwrap_err();
    assert_eq!(tz_err, SchedulerError::InvalidTimezone);
    assert!(!format!("{tz_err}").contains("SECRET/Zone"));

    assert_eq!(
        scheduler.register(TaskSchedule::cron("0 0 0 31 2 *", "UTC"), || async {}),
        Err(SchedulerError::InvalidCron)
    );

    let valid_256 = format!("0 0 0 * * *{}", " ".repeat(256 - "0 0 0 * * *".len()));
    assert_eq!(
        scheduler.register(TaskSchedule::cron(valid_256, "UTC"), || async {}),
        Err(SchedulerError::RuntimeRequired)
    );
    let invalid_257 = format!("0 0 0 * * *{}", " ".repeat(257 - "0 0 0 * * *".len()));
    assert_eq!(
        scheduler.register(TaskSchedule::cron(invalid_257, "UTC"), || async {}),
        Err(SchedulerError::InvalidCron)
    );
    assert_eq!(
        scheduler.register(
            TaskSchedule::cron("0 0 0 * * *", "x".repeat(129)),
            || async {}
        ),
        Err(SchedulerError::InvalidTimezone)
    );
    assert!(!called.load(Ordering::SeqCst));
}

#[test]
fn runtime_and_time_driver_are_required_without_consuming_capacity() {
    let scheduler = Scheduler::new(SchedulerConfig::new(1).unwrap()).unwrap();
    assert_eq!(
        scheduler.register(TaskSchedule::once(Duration::ZERO), || async {}),
        Err(SchedulerError::RuntimeRequired)
    );

    let runtime = RuntimeBuilder::new_current_thread().build().unwrap();
    let result = runtime
        .block_on(async { scheduler.register(TaskSchedule::once(Duration::ZERO), || async {}) });
    assert_eq!(result, Err(SchedulerError::RuntimeRequired));

    scheduler
        .with_time_runtime(&mut RuntimeBuilder::new_current_thread(), |rt| {
            let _entered = rt.enter();
            let task = scheduler
                .register(TaskSchedule::once(Duration::from_secs(60)), || async {})
                .unwrap();
            assert!(scheduler.cancel(task));
            assert!(!scheduler.cancel(task));
        })
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn unrepresentable_delays_and_capacity_cancel_shutdown() {
    let scheduler = Scheduler::new(SchedulerConfig::new(2).unwrap()).unwrap();
    assert_eq!(
        scheduler.register(TaskSchedule::once(Duration::MAX), || async {}),
        Err(SchedulerError::InvalidSchedule)
    );
    assert_eq!(
        scheduler.register(TaskSchedule::interval(Duration::MAX), || async {}),
        Err(SchedulerError::InvalidSchedule)
    );

    let once_count = Arc::new(AtomicUsize::new(0));
    let interval_count = Arc::new(AtomicUsize::new(0));

    let oc = Arc::clone(&once_count);
    let once = scheduler
        .register(TaskSchedule::once(Duration::from_secs(5)), move || {
            let oc = Arc::clone(&oc);
            async move {
                oc.fetch_add(1, Ordering::SeqCst);
            }
        })
        .unwrap();
    let ic = Arc::clone(&interval_count);
    let interval = scheduler
        .register(TaskSchedule::interval(Duration::from_secs(2)), move || {
            let ic = Arc::clone(&ic);
            async move {
                ic.fetch_add(1, Ordering::SeqCst);
            }
        })
        .unwrap();
    tokio_task::yield_now().await;
    assert_eq!(
        scheduler.register(TaskSchedule::once(Duration::ZERO), || async {}),
        Err(SchedulerError::TaskLimitExceeded)
    );

    tokio_time::advance(Duration::from_secs(2)).await;
    tokio_task::yield_now().await;
    assert_eq!(interval_count.load(Ordering::SeqCst), 1);

    tokio_time::advance(Duration::from_secs(3)).await;
    tokio_task::yield_now().await;
    assert_eq!(once_count.load(Ordering::SeqCst), 1);
    assert!(!scheduler.cancel(once));
    assert!(scheduler.cancel(interval));
    assert!(!scheduler.cancel(interval));

    scheduler.shutdown();
    scheduler.shutdown();
    assert_eq!(
        scheduler.register(TaskSchedule::once(Duration::ZERO), || async {}),
        Err(SchedulerError::Shutdown)
    );
}

#[tokio::test(start_paused = true)]
async fn cancellation_only_matches_issuing_scheduler_and_slow_interval_serializes() {
    let first = Scheduler::new(SchedulerConfig::default()).unwrap();
    let second = Scheduler::new(SchedulerConfig::default()).unwrap();
    let id1 = first
        .register(TaskSchedule::once(Duration::from_secs(60)), || async {})
        .unwrap();
    let id2 = second
        .register(TaskSchedule::once(Duration::from_secs(60)), || async {})
        .unwrap();
    assert!(!second.cancel(id1));
    assert!(!first.cancel(id2));
    assert!(first.cancel(id1));
    assert!(second.cancel(id2));

    let scheduler = Scheduler::new(SchedulerConfig::default()).unwrap();
    let running = Arc::new(AtomicUsize::new(0));
    let max_running = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let r = Arc::clone(&running);
    let m = Arc::clone(&max_running);
    let c = Arc::clone(&calls);
    let id = scheduler
        .register(TaskSchedule::interval(Duration::from_secs(1)), move || {
            let r = Arc::clone(&r);
            let m = Arc::clone(&m);
            let c = Arc::clone(&c);
            async move {
                let current = r.fetch_add(1, Ordering::SeqCst) + 1;
                m.fetch_max(current, Ordering::SeqCst);
                c.fetch_add(1, Ordering::SeqCst);
                tokio_time::sleep(Duration::from_secs(3)).await;
                r.fetch_sub(1, Ordering::SeqCst);
            }
        })
        .unwrap();
    tokio_task::yield_now().await;
    tokio_time::advance(Duration::from_secs(10)).await;
    tokio_task::yield_now().await;
    tokio_time::advance(Duration::from_secs(3)).await;
    tokio_task::yield_now().await;
    assert_eq!(max_running.load(Ordering::SeqCst), 1);
    assert!(calls.load(Ordering::SeqCst) <= 2);
    assert!(scheduler.cancel(id));
}

#[tokio::test(start_paused = true)]
async fn cron_runs_and_first_deadline_is_not_restarted() {
    let scheduler = Scheduler::new(SchedulerConfig::new(1).unwrap()).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    scheduler
        .register(TaskSchedule::cron("* * * * * *", "UTC"), move || {
            let c = Arc::clone(&c);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
            }
        })
        .unwrap();
    tokio_time::advance(Duration::from_secs(2)).await;
    tokio_task::yield_now().await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    scheduler.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_graceful_waits_for_drop_and_reports_timeout_honestly() {
    // 空调度器立即返回 true。
    let empty = Scheduler::new(SchedulerConfig::default()).unwrap();
    assert!(empty.shutdown_graceful(Duration::from_millis(50)).await);

    // 运行中任务在 await 点响应 abort 并完成析构后返回 true。
    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let scheduler = Scheduler::new(SchedulerConfig::default()).unwrap();
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let s = Arc::clone(&started);
    let d = Arc::clone(&dropped);
    scheduler
        .register(TaskSchedule::once(Duration::ZERO), move || {
            let s = Arc::clone(&s);
            let d = Arc::clone(&d);
            async move {
                let _flag = DropFlag(d);
                s.notify_one();
                std::future::pending::<()>().await;
            }
        })
        .unwrap();
    started.notified().await;
    assert!(scheduler.shutdown_graceful(Duration::from_secs(1)).await);
    assert!(dropped.load(Ordering::SeqCst));

    // 使用独立任务 runtime + 通道门闩模拟处于非 cancel 点的运行中任务；
    // 等待方运行在独立 time driver 上，确保无论操作系统调度如何都 100% 确定性超时返回 false，
    // 放行后再次调用立即等待清理完成并返回 true。
    let task_rt = RuntimeBuilder::new_multi_thread()
        .worker_threads(1)
        .enable_time()
        .build()
        .unwrap();
    let slow = Arc::new(Scheduler::new(SchedulerConfig::default()).unwrap());
    let entered = Arc::new(Notify::new());
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(Some(release_rx)));
    let e = Arc::clone(&entered);
    let _entered_guard = task_rt.enter();
    slow.register(TaskSchedule::once(Duration::ZERO), move || {
        let e = Arc::clone(&e);
        let release_rx = Arc::clone(&release_rx);
        async move {
            let rx = release_rx.lock().unwrap().take().unwrap();
            e.notify_one();
            let _ = rx.recv_timeout(Duration::from_secs(2));
        }
    })
    .unwrap();
    drop(_entered_guard);
    entered.notified().await;
    assert!(!slow.shutdown_graceful(Duration::from_millis(30)).await);
    let _ = release_tx.send(());
    assert!(slow.shutdown_graceful(Duration::from_secs(1)).await);
    std::thread::spawn(move || task_rt.shutdown_timeout(Duration::from_secs(1)))
        .join()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn register_shutdown_race_and_panic_cleanup() {
    for _ in 0..16 {
        let scheduler = Arc::new(Scheduler::new(SchedulerConfig::new(1).unwrap()).unwrap());
        let barrier = Arc::new(Barrier::new(3));
        let rs = Arc::clone(&scheduler);
        let rb = Arc::clone(&barrier);
        let register = tokio::spawn(async move {
            rb.wait().await;
            rs.register(TaskSchedule::once(Duration::from_secs(60)), || async {})
        });
        let ss = Arc::clone(&scheduler);
        let sb = Arc::clone(&barrier);
        let shutdown = tokio::spawn(async move {
            sb.wait().await;
            ss.shutdown();
        });
        barrier.wait().await;
        let registered = register.await.unwrap();
        shutdown.await.unwrap();
        if let Ok(task_id) = registered {
            assert!(!scheduler.cancel(task_id));
        } else {
            assert_eq!(registered, Err(SchedulerError::Shutdown));
        }
    }

    let panic_scheduler = Scheduler::new(SchedulerConfig::new(1).unwrap()).unwrap();
    let started = Arc::new(Notify::new());
    let s = Arc::clone(&started);
    panic_scheduler
        .register(TaskSchedule::once(Duration::ZERO), move || {
            let s = Arc::clone(&s);
            async move {
                s.notify_one();
                panic!("intentional scheduler panic test");
            }
        })
        .unwrap();
    started.notified().await;
    let replacement = tokio_time::timeout(Duration::from_secs(1), async {
        loop {
            match panic_scheduler.register(TaskSchedule::once(Duration::from_secs(60)), || async {})
            {
                Ok(id) => break id,
                Err(SchedulerError::TaskLimitExceeded) => tokio_task::yield_now().await,
                Err(error) => panic!("unexpected error: {error}"),
            }
        }
    })
    .await
    .unwrap();
    assert!(panic_scheduler.cancel(replacement));
}

#[test]
fn probed_runtime_cache_stays_bounded_across_many_runtimes() {
    let scheduler = Scheduler::new(SchedulerConfig::default()).unwrap();
    for _ in 0..20 {
        let runtime = RuntimeBuilder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let id = scheduler
                .register(TaskSchedule::once(Duration::from_secs(60)), || async {})
                .unwrap();
            assert!(scheduler.cancel(id));
        });
    }
}

#[cfg(feature = "global")]
#[test]
fn global_cell_lifecycle_take_replace_and_scoped_isolation() {
    use axutils_core::cell::GlobalError;
    use axutils_scheduler::global;

    // 使用 with_scoped 验证测试隔离，不污染其他用例。
    let scoped = Scheduler::new(SchedulerConfig::new(8).unwrap()).unwrap();
    let runtime = RuntimeBuilder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    global().with_scoped(scoped, || {
        runtime.block_on(async {
            let inst = global().get().unwrap();
            let id = inst
                .register(TaskSchedule::once(Duration::from_secs(60)), || async {})
                .unwrap();
            assert!(inst.cancel(id));
        });
    });

    assert_eq!(global().get().unwrap_err(), GlobalError::NotInitialized);
    global()
        .init(Scheduler::new(SchedulerConfig::default()).unwrap())
        .unwrap();
    assert_eq!(
        global()
            .init(Scheduler::new(SchedulerConfig::default()).unwrap())
            .unwrap_err(),
        GlobalError::AlreadyInitialized
    );
    let previous = global()
        .replace(Scheduler::new(SchedulerConfig::new(4).unwrap()).unwrap())
        .unwrap();
    previous.shutdown();
    let taken = global().take().unwrap();
    taken.shutdown();
    assert_eq!(global().get().unwrap_err(), GlobalError::NotInitialized);
}

#[cfg(feature = "tracing")]
#[test]
fn tracing_emits_redacted_scheduler_events() {
    use std::sync::Mutex;
    use tracing::{Dispatch, Level, callsite, dispatcher};
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    struct Guard(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Guard {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> MakeWriter<'a> for SharedBuf {
        type Writer = Guard;
        fn make_writer(&'a self) -> Self::Writer {
            Guard(Arc::clone(&self.0))
        }
    }

    let buf = SharedBuf::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buf.clone())
        .with_ansi(false)
        .with_max_level(Level::DEBUG)
        .finish();
    let dispatch = Dispatch::new(subscriber);
    let runtime = RuntimeBuilder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();

    // 先预热 register 错误与 shutdown_graceful 的 tracing callsite，再进入局部 Dispatch，
    // 消除并行测试下首次注册 callsite 与 with_default 的 tracing-core 竞态窗口。
    {
        let warmup = Scheduler::new(SchedulerConfig::default()).unwrap();
        let _ = warmup.register(TaskSchedule::cron("0 0 0 * * *", "WARMUP/Tz"), || async {});
        let _ = runtime.block_on(warmup.shutdown_graceful(Duration::from_millis(10)));
    }

    dispatcher::with_default(&dispatch, || {
        callsite::rebuild_interest_cache();
        runtime.block_on(async {
            let scheduler = Scheduler::new(SchedulerConfig::default()).unwrap();
            let err = scheduler
                .register(TaskSchedule::cron("0 0 0 * * *", "SECRET/Tz"), || async {})
                .unwrap_err();
            assert_eq!(err, SchedulerError::InvalidTimezone);
            assert!(scheduler.shutdown_graceful(Duration::from_millis(50)).await);
        });
    });

    let logs = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("scheduler_register"), "logs={logs:?}");
    assert!(logs.contains("scheduler_invalid_timezone"), "logs={logs:?}");
    assert!(
        logs.contains("scheduler_shutdown_graceful"),
        "logs={logs:?}"
    );
    assert!(!logs.contains("SECRET/Tz"), "logs={logs:?}");
}

#[test]
fn schedule_local_validation_next_delay_introspection_and_initial_delay_interval() {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::SystemTime,
    };
    use tokio::time::sleep;

    // 1. 无需 runtime 即可纯本地校验与计算下次触发延迟。
    assert!(
        TaskSchedule::once(Duration::from_secs(1))
            .validate()
            .is_ok()
    );
    assert_eq!(
        TaskSchedule::once(Duration::from_secs(5))
            .next_delay_from(SystemTime::UNIX_EPOCH)
            .unwrap(),
        Duration::from_secs(5)
    );
    assert_eq!(
        TaskSchedule::interval(Duration::ZERO).validate(),
        Err(SchedulerError::InvalidSchedule)
    );
    assert_eq!(
        TaskSchedule::cron("0 0 * * * *", "UTC")
            .next_delay_from(SystemTime::UNIX_EPOCH)
            .unwrap(),
        Duration::from_secs(3600)
    );
    assert_eq!(
        TaskSchedule::cron("bad", "UTC").validate(),
        Err(SchedulerError::InvalidCron)
    );
    assert_eq!(
        TaskSchedule::cron("0 0 * * * *", "Invalid/Zone").validate(),
        Err(SchedulerError::InvalidTimezone)
    );

    // 2. 状态自省与带首次零延迟的固定周期任务。
    let runtime = RuntimeBuilder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let scheduler = Scheduler::new(SchedulerConfig::default()).unwrap();
        assert!(!scheduler.is_shutdown());
        assert_eq!(scheduler.active_task_count(), 0);

        assert_eq!(
            scheduler.register_interval_with_initial_delay(
                Duration::ZERO,
                Duration::ZERO,
                || async {}
            ),
            Err(SchedulerError::InvalidSchedule)
        );
        assert_eq!(
            scheduler.register_interval_with_initial_delay(
                Duration::MAX,
                Duration::from_secs(1),
                || async {}
            ),
            Err(SchedulerError::InvalidSchedule)
        );
        assert_eq!(
            scheduler.register_interval_with_initial_delay(
                Duration::ZERO,
                Duration::MAX,
                || async {}
            ),
            Err(SchedulerError::InvalidSchedule)
        );
        assert_eq!(
            scheduler.register_interval_with_initial_delay(
                Duration::from_secs(u64::MAX / 2),
                Duration::from_secs(u64::MAX / 2 + 1),
                || async {}
            ),
            Err(SchedulerError::InvalidSchedule)
        );

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let id = scheduler
            .register_interval_with_initial_delay(
                Duration::ZERO,
                Duration::from_millis(25),
                move || {
                    let hits = Arc::clone(&hits_clone);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                    }
                },
            )
            .unwrap();
        assert!(scheduler.is_active(id));
        assert_eq!(scheduler.active_task_count(), 1);

        sleep(Duration::from_millis(70)).await;
        assert!(hits.load(Ordering::SeqCst) >= 2);

        assert!(scheduler.cancel(id));
        assert!(!scheduler.is_active(id));
        assert!(scheduler.shutdown_graceful(Duration::from_secs(1)).await);
        assert!(scheduler.is_shutdown());
        assert_eq!(scheduler.active_task_count(), 0);
    });
}
