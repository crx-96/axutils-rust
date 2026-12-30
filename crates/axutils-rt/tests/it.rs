//! `axutils-rt` 集成测试套件：覆盖运行时构建、跨平台信号前置校验、任务守卫与任务组。

use std::{
    future::pending,
    io,
    panic::catch_unwind,
    sync::{Arc, mpsc},
    time::Duration,
};

use axutils_core::error::{ErrorCategory, ErrorMeta};
#[cfg(feature = "task-group")]
use axutils_rt::TaskGroup;
#[cfg(feature = "signal")]
use axutils_rt::wait_for_shutdown;
use axutils_rt::{
    RtConfig, RtError, RuntimeFlavor, TaskGuard, bounded_mpsc, build_runtime, has_runtime, run,
    spawn, spawn_blocking, spawn_on, spawn_with_guard, try_current_handle, with_timeout,
};
use tokio::{
    sync::oneshot::{self, error::TryRecvError},
    task::{self, yield_now},
    time::timeout,
};

#[test]
fn config_boundaries_and_builder_validation_hold() {
    let config = RtConfig::new();
    assert_eq!(config.flavor(), RuntimeFlavor::MultiThread);
    assert_eq!(config.worker_threads(), None);
    assert_eq!(config.max_blocking_threads(), 512);
    assert_eq!(config.thread_name(), Some("axutils-runtime"));
    assert!(config.io_enabled());
    assert!(config.time_enabled());
    assert_eq!(config.shutdown_timeout(), Duration::from_secs(30));

    assert!(matches!(
        RtConfig::new().with_worker_threads(Some(0)),
        Err(RtError::InvalidConfig {
            field: "worker_threads"
        })
    ));
    assert!(RtConfig::new().with_worker_threads(Some(1_024)).is_ok());
    assert!(RtConfig::new().with_worker_threads(Some(1_025)).is_err());

    assert!(matches!(
        RtConfig::new().with_max_blocking_threads(0),
        Err(RtError::InvalidConfig {
            field: "max_blocking_threads"
        })
    ));
    assert!(RtConfig::new().with_max_blocking_threads(4_096).is_ok());
    assert!(RtConfig::new().with_max_blocking_threads(4_097).is_err());

    assert!(
        RtConfig::new()
            .with_thread_name(Some("a".repeat(64)))
            .is_ok()
    );
    assert!(
        RtConfig::new()
            .with_thread_name(Some(String::new()))
            .is_err()
    );
    assert!(
        RtConfig::new()
            .with_thread_name(Some("a\0b".into()))
            .is_err()
    );

    assert!(
        RtConfig::new()
            .with_shutdown_timeout(Duration::ZERO)
            .is_err()
    );
    assert!(
        RtConfig::new()
            .with_shutdown_timeout(Duration::from_secs(300))
            .is_ok()
    );
    assert!(
        RtConfig::new()
            .with_shutdown_timeout(Duration::from_secs(301))
            .is_err()
    );

    assert!(
        RtConfig::new()
            .with_io_enabled(false)
            .with_time_enabled(false)
            .with_flavor(RuntimeFlavor::CurrentThread)
            .builder()
            .is_ok()
    );
    assert!(
        RtConfig::new()
            .with_flavor(RuntimeFlavor::CurrentThread)
            .with_worker_threads(Some(1))
            .unwrap()
            .builder()
            .is_err()
    );
}

#[cfg(feature = "signal")]
#[test]
fn wait_for_shutdown_without_runtime_returns_runtime_required_on_all_platforms() {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    let mut future = pin!(wait_for_shutdown());
    assert!(matches!(
        future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Ready(Err(RtError::RuntimeRequired))
    ));
}

#[test]
fn run_returns_value_rejects_nested_runtime_and_resumes_panic() {
    assert!(!has_runtime());
    assert!(matches!(
        try_current_handle(),
        Err(RtError::RuntimeRequired)
    ));
    assert_eq!(run(&RtConfig::new(), async { 42 }).unwrap(), 42);

    let panic = catch_unwind(|| {
        let _ = run(&RtConfig::new(), async { panic!("sentinel") });
    });
    assert!(panic.is_err());

    run(&RtConfig::new(), async {
        assert!(matches!(
            build_runtime(&RtConfig::new()),
            Err(RtError::NestedRuntime)
        ));
    })
    .unwrap();
}

#[tokio::test]
async fn spawn_timeout_and_channel_use_current_runtime() {
    assert!(has_runtime());
    assert_eq!(spawn(async { 7 }).unwrap().await.unwrap(), 7);
    let handle = try_current_handle().unwrap();
    assert_eq!(spawn_on(&handle, async { 8 }).await.unwrap(), 8);
    assert_eq!(spawn_blocking(|| 9).unwrap().await.unwrap(), 9);
    assert!(matches!(
        bounded_mpsc::<u8>(0),
        Err(RtError::InvalidConfig {
            field: "channel_capacity"
        })
    ));
    let (tx, mut rx) = bounded_mpsc(1).unwrap();
    tx.send(9).await.unwrap();
    assert_eq!(rx.recv().await, Some(9));
    assert!(matches!(
        with_timeout(Duration::from_millis(1), pending::<()>()).await,
        Err(RtError::Timeout)
    ));
    assert_eq!(
        with_timeout(Duration::from_secs(1), async { 11 }).await,
        Ok(11)
    );
}

#[tokio::test]
async fn task_guard_aborts_on_last_drop_and_preserves_blocking_release() {
    let (started, ready) = oneshot::channel();
    let (alive, mut released) = oneshot::channel::<()>();
    let guard = spawn_with_guard(async move {
        let _alive = alive;
        started.send(()).unwrap();
        pending::<Result<u32, &'static str>>().await
    })
    .unwrap();
    let owner = Arc::new(guard);
    let last_owner = Arc::clone(&owner);
    timeout(Duration::from_secs(2), ready)
        .await
        .unwrap()
        .unwrap();

    drop(owner);
    assert!(!last_owner.is_finished());
    yield_now().await;
    assert!(matches!(released.try_recv(), Err(TryRecvError::Empty)));

    drop(last_owner);
    assert!(
        timeout(Duration::from_secs(2), released)
            .await
            .unwrap()
            .is_err()
    );

    let (started, ready) = oneshot::channel();
    let (release, wait) = mpsc::channel();
    let (output, mut output_released) = oneshot::channel::<()>();
    let task = task::spawn_blocking(move || {
        started.send(()).unwrap();
        wait.recv().unwrap();
        output
    });
    let completion = task.abort_handle();
    let guard = TaskGuard::new(task);
    timeout(Duration::from_secs(2), ready)
        .await
        .unwrap()
        .unwrap();
    assert!(format!("{guard:?}").contains("TaskGuard"));
    drop(guard);
    yield_now().await;
    assert!(!completion.is_finished());
    assert!(matches!(
        output_released.try_recv(),
        Err(TryRecvError::Empty)
    ));
    release.send(()).unwrap();
    timeout(Duration::from_secs(2), async {
        while !completion.is_finished() {
            yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rt_error_redacts_display_debug_source_and_implements_error_meta() {
    let sensitive = "secret-provider-message";
    let aborted = tokio::spawn(pending::<()>());
    aborted.abort();
    let join_err = aborted.await.unwrap_err();
    let rt_join = RtError::from_join_error(&join_err);
    assert_eq!(
        rt_join,
        RtError::Join {
            cancelled: true,
            panic: false
        }
    );
    assert_eq!(rt_join.category(), ErrorCategory::Internal);
    assert_eq!(rt_join.error_code(), "rt_join_failed");
    assert!(std::error::Error::source(&rt_join).is_none());

    let cases = [
        (
            RtError::InvalidConfig {
                field: "worker_threads",
            },
            ErrorCategory::Config,
            "rt_invalid_config",
        ),
        (
            RtError::RuntimeRequired,
            ErrorCategory::Config,
            "rt_runtime_required",
        ),
        (
            RtError::NestedRuntime,
            ErrorCategory::Conflict,
            "rt_nested_runtime",
        ),
        (
            RtError::RuntimeBuild {
                kind: io::Error::other(sensitive).kind(),
            },
            ErrorCategory::Io,
            "rt_runtime_build",
        ),
        (RtError::Timeout, ErrorCategory::Timeout, "rt_timeout"),
        (
            RtError::Signal {
                kind: io::Error::other(sensitive).kind(),
            },
            ErrorCategory::Io,
            "rt_signal_failed",
        ),
        (
            RtError::TaskGroupClosed,
            ErrorCategory::Conflict,
            "rt_task_group_closed",
        ),
        (
            RtError::TaskGroupShutdownTimeout { remaining_tasks: 2 },
            ErrorCategory::Timeout,
            "rt_task_group_shutdown_timeout",
        ),
    ];
    for (err, category, code) in cases {
        assert_eq!(err.category(), category);
        assert_eq!(err.error_code(), code);
        assert!(!err.to_string().contains(sensitive));
        assert!(!format!("{err:?}").contains(sensitive));
        assert!(std::error::Error::source(&err).is_none());
    }
    assert!(RtError::Timeout.is_timeout());
    assert!(RtError::Timeout.is_retryable());
}

#[cfg(feature = "task-group")]
#[test]
fn open_task_group_rejects_spawn_and_shutdown_without_runtime() {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    let group = TaskGroup::new();
    assert!(matches!(
        group.spawn(async {}),
        Err(RtError::RuntimeRequired)
    ));
    assert!(matches!(
        group.spawn_blocking(|| ()),
        Err(RtError::RuntimeRequired)
    ));
    let mut shutdown = pin!(group.shutdown(Duration::from_secs(1)));
    assert!(matches!(
        shutdown
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Ready(Err(RtError::RuntimeRequired))
    ));
    assert!(!group.is_closed());
    assert!(!group.cancellation_token().is_cancelled());
}

#[cfg(feature = "task-group")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_group_close_is_linearized_and_shutdown_uses_tokio_time() {
    use tokio::sync::Barrier;

    let group = TaskGroup::default();
    let token = group.cancellation_token();
    group.spawn(async move { token.cancelled().await }).unwrap();
    group.shutdown(Duration::from_secs(1)).await.unwrap();
    assert!(group.is_closed());
    assert!(matches!(
        group.spawn(async {}),
        Err(RtError::TaskGroupClosed)
    ));

    let blocked = TaskGroup::new();
    blocked.spawn(pending::<()>()).unwrap();
    assert!(matches!(
        blocked.shutdown(Duration::from_secs(301)).await,
        Err(RtError::InvalidConfig {
            field: "task_group_grace"
        })
    ));
    assert!(matches!(
        blocked.shutdown(Duration::from_millis(5)).await,
        Err(RtError::TaskGroupShutdownTimeout { remaining_tasks: 1 })
    ));

    let racing = TaskGroup::new();
    let barrier = Arc::new(Barrier::new(2));
    let spawn_task = {
        let racing = racing.clone();
        let barrier = barrier.clone();
        tokio::spawn(async move {
            barrier.wait().await;
            racing.spawn(async {})
        })
    };
    barrier.wait().await;
    racing.close();
    let _ = spawn_task.await.unwrap();
    assert!(matches!(
        racing.spawn(async {}),
        Err(RtError::TaskGroupClosed)
    ));

    let aborted = TaskGroup::new();
    let handle = aborted.spawn(pending::<()>()).unwrap();
    handle.abort();
    let _ = handle.await;
    yield_now().await;
    aborted.shutdown(Duration::from_secs(1)).await.unwrap();
    assert_eq!(aborted.remaining_tasks(), 0);
}

#[cfg(feature = "task-group")]
#[test]
fn task_group_reentrant_drop_on_shutdown_runtime_does_not_deadlock() {
    struct ReenterOnDrop {
        group: TaskGroup,
        observed: mpsc::Sender<usize>,
    }

    impl Drop for ReenterOnDrop {
        fn drop(&mut self) {
            self.group.close();
            self.observed.send(self.group.remaining_tasks()).unwrap();
        }
    }

    for blocking in [false, true] {
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            use tokio::runtime::Builder;
            let runtime = Builder::new_current_thread().build().unwrap();
            let handle = runtime.handle().clone();
            drop(runtime);
            let _entered = handle.enter();
            let group = TaskGroup::new();
            let (drop_sender, drop_receiver) = mpsc::channel();
            let reenter = ReenterOnDrop {
                group: group.clone(),
                observed: drop_sender,
            };
            if blocking {
                drop(group.spawn_blocking(move || drop(reenter)).unwrap());
            } else {
                drop(
                    group
                        .spawn(async move {
                            let _reenter = reenter;
                            pending::<()>().await;
                        })
                        .unwrap(),
                );
            }
            assert_eq!(drop_receiver.try_recv().unwrap(), 1);
            assert!(group.is_closed());
            assert_eq!(group.remaining_tasks(), 0);
            sender.send(()).unwrap();
        });
        receiver
            .recv_timeout(Duration::from_secs(3))
            .expect("task drop reentering group must not deadlock");
        worker.join().unwrap();
    }
}

#[test]
fn task_guard_join_cancel_into_inner_and_bounded_broadcast_work() {
    use axutils_rt::{bounded_broadcast, join, spawn, spawn_with_guard};

    // bounded_broadcast 边界校验。
    assert_eq!(
        bounded_broadcast::<u32>(0).unwrap_err(),
        RtError::InvalidConfig {
            field: "channel_capacity"
        }
    );
    assert_eq!(
        bounded_broadcast::<u32>(1_000_001).unwrap_err(),
        RtError::InvalidConfig {
            field: "channel_capacity"
        }
    );
    let tx = bounded_broadcast::<u32>(4).unwrap();
    let mut rx1 = tx.subscribe();
    let mut rx2 = tx.subscribe();
    tx.send(7).unwrap();
    assert_eq!(rx1.try_recv().unwrap(), 7);
    assert_eq!(rx2.try_recv().unwrap(), 7);

    let rt = build_runtime(&RtConfig::new().with_flavor(RuntimeFlavor::CurrentThread)).unwrap();
    rt.block_on(async {
        let g1 = spawn_with_guard(async { 42u32 }).unwrap();
        assert_eq!(g1.join().await.unwrap(), 42);

        let g2 = spawn_with_guard(async { std::future::pending::<u32>().await }).unwrap();
        assert_eq!(g2.cancel_and_wait().await.unwrap(), None);

        let g3 = spawn_with_guard(async { 99u32 }).unwrap();
        let raw = g3.into_inner();
        assert_eq!(join(raw).await.unwrap(), 99);

        let panicking = spawn(async { panic!("boom") }).unwrap();
        assert!(matches!(
            join(panicking).await,
            Err(RtError::Join { panic: true, .. })
        ));
    });
}

#[cfg(feature = "task-group")]
#[test]
fn task_group_drain_and_spawn_on_work() {
    use axutils_rt::TaskGroup;
    use tokio::time::sleep;

    let rt = build_runtime(&RtConfig::new().with_flavor(RuntimeFlavor::CurrentThread)).unwrap();
    let handle = rt.handle().clone();
    let group = TaskGroup::new();

    // 非 runtime 线程通过 spawn_on 提交任务。
    let task_handle = group
        .spawn_on(&handle, async {
            sleep(Duration::from_millis(15)).await;
            77u32
        })
        .unwrap();

    rt.block_on(async {
        // drain 只关闭入口、不触发 cancel，等待任务自然完成。
        let token = group.cancellation_token();
        group.drain(Duration::from_secs(2)).await.unwrap();
        assert!(group.is_closed());
        assert!(!token.is_cancelled());
        assert_eq!(task_handle.await.unwrap(), 77);
        assert_eq!(
            group.spawn_on(&handle, async {}).unwrap_err(),
            RtError::TaskGroupClosed
        );
    });
}
