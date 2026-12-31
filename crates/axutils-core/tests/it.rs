//! `axutils-core` 统一集成测试套件。
//!
//! 覆盖错误元数据、纯标准库 `GlobalCell`（同步/异步作用域零串味与并发单飞）、
//! 脱敏凭据、`telemetry` 惰性计时宏、连续索引森林构建、16 分片 `KeyedAdmission`
//! （含零分配拒绝实证）与词法路径操作。

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

thread_local! {
    static COUNTING_ENABLED: Cell<bool> = const { Cell::new(false) };
    static THREAD_ALLOC_COUNT: Cell<usize> = const { Cell::new(0) };
}

struct ThreadCountingAllocator;

// 仅在测试二进制中用于统计当前线程堆分配次数，验证 KeyedAdmission 拒绝路径 0 分配契约。
unsafe impl GlobalAlloc for ThreadCountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = COUNTING_ENABLED.try_with(|enabled| {
            if enabled.get() {
                let _ = THREAD_ALLOC_COUNT.try_with(|count| count.set(count.get() + 1));
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let _ = COUNTING_ENABLED.try_with(|enabled| {
            if enabled.get() {
                let _ = THREAD_ALLOC_COUNT.try_with(|count| count.set(count.get() + 1));
            }
        });
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL_ALLOC: ThreadCountingAllocator = ThreadCountingAllocator;

fn measure_allocs<R>(f: impl FnOnce() -> R) -> (R, usize) {
    THREAD_ALLOC_COUNT.with(|count| count.set(0));
    COUNTING_ENABLED.with(|enabled| enabled.set(true));
    let result = f();
    COUNTING_ENABLED.with(|enabled| enabled.set(false));
    let allocs = THREAD_ALLOC_COUNT.with(Cell::get);
    (result, allocs)
}

mod error_meta {
    use std::{error::Error, fmt};

    use axutils_core::{
        cell::GlobalError,
        concurrency::AdmissionError,
        error::{ErrorCategory, ErrorMeta},
        tree::TreeBuildError,
    };

    #[derive(Debug)]
    struct SampleError(ErrorCategory);

    impl fmt::Display for SampleError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "sample:{}", self.0)
        }
    }

    impl Error for SampleError {}

    impl ErrorMeta for SampleError {
        fn category(&self) -> ErrorCategory {
            self.0
        }

        fn error_code(&self) -> &'static str {
            "sample_error"
        }
    }

    #[test]
    fn category_display_and_default_meta_semantics() {
        let cases = [
            (ErrorCategory::InvalidInput, "invalid_input", false, false),
            (ErrorCategory::Config, "config", false, false),
            (ErrorCategory::Timeout, "timeout", true, true),
            (ErrorCategory::RateLimited, "rate_limited", true, false),
            (ErrorCategory::Unavailable, "unavailable", true, false),
            (ErrorCategory::Conflict, "conflict", false, false),
            (ErrorCategory::Auth, "auth", false, false),
            (ErrorCategory::Codec, "codec", false, false),
            (ErrorCategory::Io, "io", false, false),
            (ErrorCategory::Internal, "internal", false, false),
        ];

        for (category, expected_str, retryable, timeout) in cases {
            assert_eq!(category.as_str(), expected_str);
            assert_eq!(category.to_string(), expected_str);
            let err = SampleError(category);
            assert_eq!(err.category(), category);
            assert_eq!(err.error_code(), "sample_error");
            assert_eq!(err.is_retryable(), retryable);
            assert_eq!(err.is_timeout(), timeout);
        }
    }

    #[test]
    fn core_errors_implement_error_meta() {
        assert_eq!(
            GlobalError::NotInitialized.category(),
            ErrorCategory::Config
        );
        assert_eq!(
            GlobalError::NotInitialized.error_code(),
            "global_not_initialized"
        );
        assert!(!GlobalError::NotInitialized.is_retryable());
        assert_eq!(
            GlobalError::AlreadyInitialized.category(),
            ErrorCategory::Conflict
        );
        assert_eq!(
            GlobalError::AlreadyInitialized.error_code(),
            "global_already_initialized"
        );

        assert_eq!(
            TreeBuildError::DuplicateId.category(),
            ErrorCategory::Conflict
        );
        assert_eq!(
            TreeBuildError::MissingParent.error_code(),
            "tree_missing_parent"
        );
        assert_eq!(TreeBuildError::Cycle.error_code(), "tree_cycle");
        assert_eq!(
            TreeBuildError::DepthExceeded.error_code(),
            "tree_depth_exceeded"
        );
        assert!(!TreeBuildError::Cycle.is_retryable());
        for err in [
            TreeBuildError::DuplicateId,
            TreeBuildError::MissingParent,
            TreeBuildError::Cycle,
            TreeBuildError::DepthExceeded,
        ] {
            assert!(!err.to_string().is_empty());
        }
        assert!(!GlobalError::NotInitialized.to_string().is_empty());
        assert!(!GlobalError::AlreadyInitialized.to_string().is_empty());

        assert_eq!(AdmissionError::Busy.category(), ErrorCategory::Conflict);
        assert_eq!(AdmissionError::Busy.error_code(), "admission_busy");
        assert!(AdmissionError::Busy.is_retryable());
        assert_eq!(AdmissionError::Full.category(), ErrorCategory::RateLimited);
        assert_eq!(AdmissionError::Full.error_code(), "admission_full");
        assert!(AdmissionError::Full.is_retryable());
    }
}

mod global_cell {
    use std::{
        panic::{AssertUnwindSafe, catch_unwind},
        sync::{
            Arc, Barrier,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
        time::Duration,
    };

    use axutils_core::cell::{GlobalCell, GlobalError};
    use tokio::{
        sync::{Barrier as AsyncBarrier, Notify},
        task, time,
    };

    #[test]
    fn lifecycle_init_get_replace_take_and_redacted_debug() {
        let cell: GlobalCell<String> = GlobalCell::new();
        assert!(!cell.is_initialized());
        assert_eq!(cell.get().unwrap_err(), GlobalError::NotInitialized);

        let first = cell.init(String::from("super-secret-value")).unwrap();
        assert!(cell.is_initialized());
        assert_eq!(first.as_str(), "super-secret-value");
        assert_eq!(
            cell.init(String::from("second")).unwrap_err(),
            GlobalError::AlreadyInitialized
        );

        let debug_text = format!("{cell:?}");
        assert!(!debug_text.contains("super-secret-value"));
        assert!(debug_text.contains("initialized: Some(true)"));

        let previous = cell.replace(String::from("updated")).unwrap();
        assert!(Arc::ptr_eq(&first, &previous));
        assert_eq!(cell.get().unwrap().as_str(), "updated");

        let removed = cell.take().unwrap();
        assert_eq!(removed.as_str(), "updated");
        assert!(!cell.is_initialized());
        assert_eq!(cell.get().unwrap_err(), GlobalError::NotInitialized);

        cell.init(String::from("reinitialized")).unwrap();
        assert_eq!(cell.get().unwrap().as_str(), "reinitialized");
    }

    #[test]
    fn sync_with_scoped_supports_nesting_unwind_and_multithread_isolation() {
        static SHARED_CELL: GlobalCell<usize> = GlobalCell::new();
        let _ = SHARED_CELL.replace(999);

        // 嵌套覆盖与 panic unwind 后自动恢复。
        let nested = SHARED_CELL.with_scoped(1, || {
            assert_eq!(*SHARED_CELL.get().unwrap(), 1);
            let inner_panic = catch_unwind(AssertUnwindSafe(|| {
                SHARED_CELL.with_scoped(2, || {
                    assert_eq!(*SHARED_CELL.get().unwrap(), 2);
                    panic!("unwind inside nested scope");
                });
            }));
            assert!(inner_panic.is_err());
            *SHARED_CELL.get().unwrap()
        });
        assert_eq!(nested, 1);
        assert_eq!(*SHARED_CELL.get().unwrap(), 999);

        // 8 线程并发各自设置局部覆盖，验证严格零串味。
        let barrier = Arc::new(Barrier::new(9));
        let workers: Vec<_> = (0..8usize)
            .map(|id| {
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    SHARED_CELL.with_scoped(id, || {
                        barrier.wait();
                        for _ in 0..200 {
                            assert_eq!(*SHARED_CELL.get().unwrap(), id);
                            thread::yield_now();
                        }
                    });
                    assert_eq!(*SHARED_CELL.get().unwrap(), 999);
                })
            })
            .collect();

        // 主线程不设覆盖，应始终只观察到全局值。
        barrier.wait();
        for _ in 0..200 {
            assert_eq!(*SHARED_CELL.get().unwrap(), 999);
            thread::yield_now();
        }
        for worker in workers {
            worker.join().unwrap();
        }
        let _ = SHARED_CELL.take();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn async_with_scoped_isolates_concurrent_tasks_across_thread_migrations() {
        let cell = Arc::new(GlobalCell::<usize>::new());
        cell.init(10_000).unwrap();

        let mut handles = Vec::new();
        for task_id in 0..16usize {
            let cell = Arc::clone(&cell);
            handles.push(task::spawn(async move {
                cell.with_scoped_async(task_id, async {
                    for step in 0..32usize {
                        assert_eq!(*cell.get().unwrap(), task_id);
                        if step % 5 == 0 {
                            // 嵌套内层异步覆盖
                            cell.with_scoped_async(task_id + 1_000, async {
                                assert_eq!(*cell.get().unwrap(), task_id + 1_000);
                                task::yield_now().await;
                                assert_eq!(*cell.get().unwrap(), task_id + 1_000);
                            })
                            .await;
                            assert_eq!(*cell.get().unwrap(), task_id);
                        }
                        task::yield_now().await;
                    }
                    *cell.get().unwrap()
                })
                .await
            }));
        }

        // 同任务内 join! 并发交替轮询两个不同作用域，验证零串味。
        let (left, right) = tokio::join!(
            cell.with_scoped_async(111, async {
                for _ in 0..20 {
                    assert_eq!(*cell.get().unwrap(), 111);
                    task::yield_now().await;
                }
                *cell.get().unwrap()
            }),
            cell.with_scoped_async(222, async {
                for _ in 0..20 {
                    assert_eq!(*cell.get().unwrap(), 222);
                    task::yield_now().await;
                }
                *cell.get().unwrap()
            })
        );
        assert_eq!((left, right), (111, 222));
        assert_eq!(*cell.get().unwrap(), 10_000);

        for (expected, handle) in handles.into_iter().enumerate() {
            assert_eq!(handle.await.unwrap(), expected);
        }
        assert_eq!(*cell.get().unwrap(), 10_000);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn get_or_try_init_async_runs_single_flight_under_high_concurrency() {
        let cell = Arc::new(GlobalCell::<usize>::new());
        let init_calls = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(AsyncBarrier::new(16));

        let mut handles = Vec::new();
        for _ in 0..16 {
            let cell = Arc::clone(&cell);
            let init_calls = Arc::clone(&init_calls);
            let start = Arc::clone(&start);
            handles.push(task::spawn(async move {
                start.wait().await;
                cell.get_or_try_init_async(|| {
                    let init_calls = Arc::clone(&init_calls);
                    async move {
                        let seq = init_calls.fetch_add(1, Ordering::SeqCst) + 1;
                        time::sleep(Duration::from_millis(25)).await;
                        Ok::<usize, &'static str>(seq * 42)
                    }
                })
                .await
                .unwrap()
            }));
        }

        let mut results = Vec::new();
        for handle in handles {
            results.push(handle.await.unwrap());
        }

        assert_eq!(init_calls.load(Ordering::SeqCst), 1);
        for item in &results {
            assert_eq!(**item, 42);
            assert!(Arc::ptr_eq(&results[0], item));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn get_or_try_init_async_recovers_after_leader_error_or_cancellation() {
        // 场景 1：领导者返回错误，等待者自动接棒成功。
        let cell = Arc::new(GlobalCell::<usize>::new());
        let leader_started = Arc::new(Notify::new());

        let cell_a = Arc::clone(&cell);
        let started_a = Arc::clone(&leader_started);
        let leader = task::spawn(async move {
            cell_a
                .get_or_try_init_async(|| async move {
                    started_a.notify_one();
                    time::sleep(Duration::from_millis(25)).await;
                    Err::<usize, &'static str>("boom")
                })
                .await
        });

        leader_started.notified().await;
        let follower_result = cell
            .get_or_try_init_async(|| async { Ok::<usize, &'static str>(77) })
            .await
            .unwrap();
        assert_eq!(leader.await.unwrap().unwrap_err(), "boom");
        assert_eq!(*follower_result, 77);
        assert_eq!(*cell.get().unwrap(), 77);

        // 场景 2：领导者被超时取消（Future drop），等待者自动接棒不死锁。
        let _ = cell.take();
        let cancel_started = Arc::new(Notify::new());
        let cell_b = Arc::clone(&cell);
        let cancel_notify = Arc::clone(&cancel_started);
        let cancelled = task::spawn(async move {
            let _ = time::timeout(
                Duration::from_millis(25),
                cell_b.get_or_try_init_async(|| async move {
                    cancel_notify.notify_one();
                    time::sleep(Duration::from_secs(10)).await;
                    Ok::<usize, ()>(1)
                }),
            )
            .await;
        });

        cancel_started.notified().await;
        let successor = cell
            .get_or_try_init_async(|| async { Ok::<usize, ()>(88) })
            .await
            .unwrap();
        cancelled.await.unwrap();
        assert_eq!(*successor, 88);

        // 场景 3：局部覆盖生效期间调用 get_or_try_init_async 直接命中覆盖，不触发初始化。
        let _ = cell.take();
        let called = Arc::new(AtomicUsize::new(0));
        let val = cell
            .with_scoped_async(555, async {
                let called = Arc::clone(&called);
                cell.get_or_try_init_async(|| async move {
                    called.fetch_add(1, Ordering::SeqCst);
                    Ok::<usize, ()>(1)
                })
                .await
                .unwrap()
            })
            .await;
        assert_eq!(*val, 555);
        assert_eq!(called.load(Ordering::SeqCst), 0);
        assert!(!cell.is_initialized());
    }
}

mod secret {
    use axutils_core::secret::{REDACTED_PLACEHOLDER, Redacted, Secret, SecretBytes, SecretString};

    #[test]
    fn debug_and_display_never_leak_plaintext() {
        let raw = "top-secret-password-123";
        let redacted = Redacted::from(raw.to_owned());
        let secret = Secret::from(raw.to_owned());
        let secret_str = SecretString::from(raw);
        let secret_bytes = SecretBytes::from(raw.as_bytes());

        for formatted in [
            format!("{redacted:?}"),
            format!("{redacted}"),
            format!("{secret:?}"),
            format!("{secret}"),
            format!("{secret_str:?}"),
            format!("{secret_str}"),
            format!("{secret_bytes:?}"),
            format!("{secret_bytes}"),
        ] {
            assert_eq!(formatted, REDACTED_PLACEHOLDER);
            assert!(!formatted.contains(raw));
        }

        assert_eq!(redacted.expose(), raw);
        assert_eq!(secret.expose(), raw);
        assert_eq!(secret_str.expose(), raw);
        assert_eq!(secret_str.len(), raw.len());
        assert!(!secret_str.is_empty());
        assert_eq!(secret_bytes.expose(), raw.as_bytes());
        assert_eq!(secret_bytes.len(), raw.len());
        assert!(!secret_bytes.is_empty());

        let mut mutable_redacted = Redacted::new(String::from("x"));
        mutable_redacted.expose_mut().push('y');
        assert_eq!(mutable_redacted.into_inner(), "xy");

        let mut mutable_secret = Secret::new(String::from("a"));
        mutable_secret.expose_mut().push('b');
        assert_eq!(mutable_secret.into_inner(), "ab");

        let owned_str = SecretString::from(String::from("owned"));
        assert_eq!(owned_str.expose(), "owned");
        let owned_bytes = SecretBytes::from(vec![9_u8, 8]);
        assert_eq!(owned_bytes.expose(), &[9_u8, 8]);
    }

    #[cfg(feature = "zeroize")]
    #[test]
    fn zeroize_clears_secret_buffers() {
        use axutils_core::secret::Zeroize;

        let mut secret = Secret::new(String::from("sensitive"));
        secret.zeroize();
        assert!(secret.expose().is_empty());

        let mut secret_str = SecretString::new("api-key");
        secret_str.zeroize();
        assert!(secret_str.is_empty());

        let mut secret_bytes = SecretBytes::new(vec![1_u8, 2, 3, 4]);
        secret_bytes.zeroize();
        assert!(secret_bytes.is_empty());
    }
}

mod telemetry {
    use std::time::{Duration, Instant};

    use axutils_core::{
        cell::GlobalError,
        telemetry::{
            duration_ms, duration_to_ms, elapsed_ms, maybe_start_timer, record_operation_event,
        },
    };

    #[test]
    fn duration_helpers_saturate_and_handle_none() {
        assert_eq!(duration_to_ms(Duration::from_millis(42)), 42);
        assert_eq!(duration_to_ms(Duration::MAX), u64::MAX);
        assert_eq!(elapsed_ms(None), 0);
        assert!(duration_ms(Instant::now()) < 5_000);
        assert!(elapsed_ms(Some(Instant::now())) < 5_000);
    }

    #[cfg(not(feature = "tracing"))]
    #[test]
    fn macros_are_zero_cost_noops_without_tracing_feature() {
        let started = maybe_start_timer!("axutils::test");
        assert!(started.is_none());
        let ok: Result<(), GlobalError> = Ok(());
        record_operation_event!("axutils::test", "probe", &ok, started);
        let err: Result<(), GlobalError> = Err(GlobalError::NotInitialized);
        record_operation_event!("axutils::test", "probe", &err, started);
    }

    #[cfg(feature = "tracing")]
    #[test]
    fn macros_respect_level_gate_and_emit_redacted_fields() {
        use std::{
            collections::BTreeMap,
            sync::{Arc, Mutex},
        };

        use tracing::{
            Event, Level, Metadata, Subscriber,
            field::{Field, Visit},
            span, subscriber,
        };

        #[derive(Clone, Debug)]
        struct CapturedEvent {
            target: String,
            level: Level,
            fields: BTreeMap<String, String>,
        }

        struct FieldVisitor<'a> {
            fields: &'a mut BTreeMap<String, String>,
        }

        impl Visit for FieldVisitor<'_> {
            fn record_str(&mut self, field: &Field, value: &str) {
                self.fields
                    .insert(field.name().to_owned(), value.to_owned());
            }

            fn record_u64(&mut self, field: &Field, value: u64) {
                self.fields
                    .insert(field.name().to_owned(), value.to_string());
            }

            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                self.fields
                    .insert(field.name().to_owned(), format!("{value:?}"));
            }
        }

        struct FilteringSubscriber {
            max_level: Level,
            events: Arc<Mutex<Vec<CapturedEvent>>>,
        }

        impl Subscriber for FilteringSubscriber {
            fn enabled(&self, metadata: &Metadata<'_>) -> bool {
                metadata.level() <= &self.max_level
            }

            fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
                span::Id::from_u64(1)
            }

            fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}

            fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}

            fn event(&self, event: &Event<'_>) {
                let mut fields = BTreeMap::new();
                event.record(&mut FieldVisitor {
                    fields: &mut fields,
                });
                self.events.lock().unwrap().push(CapturedEvent {
                    target: event.metadata().target().to_owned(),
                    level: *event.metadata().level(),
                    fields,
                });
            }

            fn enter(&self, _span: &span::Id) {}

            fn exit(&self, _span: &span::Id) {}
        }

        // 仅允许 ERROR 级别时，WARN 门控必须跳过计时返回 None。
        let error_only_events = Arc::new(Mutex::new(Vec::new()));
        let error_only = FilteringSubscriber {
            max_level: Level::ERROR,
            events: Arc::clone(&error_only_events),
        };
        subscriber::with_default(error_only, || {
            assert!(maybe_start_timer!("axutils::test").is_none());
        });

        // 允许 DEBUG 级别时，计时器启动且 Ok/Err 均发出结构化脱敏事件。
        let events = Arc::new(Mutex::new(Vec::new()));
        let debug_sub = FilteringSubscriber {
            max_level: Level::DEBUG,
            events: Arc::clone(&events),
        };
        subscriber::with_default(debug_sub, || {
            let started = maybe_start_timer!("axutils::test");
            assert!(started.is_some());

            let ok: Result<(), GlobalError> = Ok(());
            record_operation_event!("axutils::test", "init", &ok, started);

            let err: Result<(), GlobalError> = Err(GlobalError::NotInitialized);
            record_operation_event!("axutils::test", "init", &err, started);
        });

        let captured = events.lock().unwrap();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0].target, "axutils::test");
        assert_eq!(captured[0].level, Level::DEBUG);
        assert_eq!(
            captured[0].fields.get("outcome").map(String::as_str),
            Some("success")
        );
        assert_eq!(captured[1].level, Level::WARN);
        assert_eq!(
            captured[1].fields.get("error_category").map(String::as_str),
            Some("config")
        );
        assert_eq!(
            captured[1].fields.get("error_code").map(String::as_str),
            Some("global_not_initialized")
        );
    }
}

mod tree {
    use axutils_core::tree::{self, TreeBuildError, TreeNode};

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Record {
        id: u32,
        parent: Option<u32>,
        order: i16,
    }

    fn record(id: u32, parent: Option<u32>, order: i16) -> Record {
        Record { id, parent, order }
    }

    fn forest(records: Vec<Record>, depth: usize) -> Result<Vec<TreeNode<Record>>, TreeBuildError> {
        tree::build_forest(
            records,
            depth,
            |row| row.id,
            |row| row.parent,
            |row| row.order,
        )
    }

    #[test]
    fn roots_and_children_sort_by_order_then_id_independent_of_input() {
        let records = vec![
            record(30, Some(10), 2),
            record(20, None, 0),
            record(40, Some(10), -1),
            record(11, Some(10), 2),
            record(10, None, 0),
            record(50, None, -1),
        ];
        let expected = forest(records.clone(), 2).unwrap();
        let reversed = forest(records.into_iter().rev().collect(), 2).unwrap();
        assert_eq!(expected, reversed);
        assert_eq!(
            expected.iter().map(|node| node.item.id).collect::<Vec<_>>(),
            [50, 10, 20]
        );
        assert_eq!(
            expected[1]
                .children
                .iter()
                .map(|node| node.item.id)
                .collect::<Vec<_>>(),
            [40, 11, 30]
        );
    }

    #[test]
    fn empty_input_accepts_zero_depth_without_reading_metadata() {
        let result = tree::build_forest::<(), u32, i16>(
            vec![],
            0,
            |_| panic!("不应提取空输入"),
            |_| panic!("不应提取空输入"),
            |_| panic!("不应提取空输入"),
        );
        assert_eq!(result.unwrap(), []);
        assert!(forest(vec![], usize::MAX).unwrap().is_empty());
    }

    #[test]
    fn nonempty_input_rejects_zero_depth_before_reading_metadata() {
        let result = tree::build_forest::<(), u32, i16>(
            vec![()],
            0,
            |_| panic!("零深度应先拒绝"),
            |_| panic!("零深度应先拒绝"),
            |_| panic!("零深度应先拒绝"),
        );
        assert_eq!(result.unwrap_err(), TreeBuildError::DepthExceeded);
    }

    #[test]
    fn rejects_duplicate_ids_even_when_relationships_differ() {
        assert_eq!(
            forest(vec![record(1, None, 0), record(1, Some(1), 1)], 8).unwrap_err(),
            TreeBuildError::DuplicateId
        );
    }

    #[test]
    fn rejects_missing_parent_even_beside_valid_roots() {
        assert_eq!(
            forest(vec![record(1, None, 0), record(2, Some(3), 0)], 8).unwrap_err(),
            TreeBuildError::MissingParent
        );
    }

    #[test]
    fn rejects_self_loop_and_independent_cycles_without_dropping_nodes() {
        for records in [
            vec![record(1, Some(1), 0)],
            vec![record(1, Some(2), 0), record(2, Some(1), 0)],
            vec![
                record(1, None, 0),
                record(2, Some(3), 0),
                record(3, Some(2), 0),
                record(4, Some(3), 0),
            ],
        ] {
            assert_eq!(forest(records, 8).unwrap_err(), TreeBuildError::Cycle);
        }
    }

    #[test]
    fn root_depth_is_one_and_depth_limit_is_inclusive() {
        assert!(forest(vec![record(1, None, 0)], 1).is_ok());
        let records = vec![
            record(1, None, 0),
            record(2, Some(1), 0),
            record(3, Some(2), 0),
        ];
        assert_eq!(
            forest(records.clone(), 2).unwrap_err(),
            TreeBuildError::DepthExceeded
        );
        assert!(forest(records.clone(), 3).is_ok());
        assert!(forest(records, usize::MAX).is_ok());
    }

    #[test]
    fn identifiers_and_sort_values_need_no_clone_or_copy() {
        #[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
        struct Id(String);
        #[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
        struct Order(i16);

        let mut id_calls = 0;
        let mut parent_calls = 0;
        let mut order_calls = 0;
        let records = vec![("child", Some("root")), ("root", None)];
        let result = tree::build_forest(
            records,
            2,
            |row| {
                id_calls += 1;
                Id(row.0.to_owned())
            },
            |row| {
                parent_calls += 1;
                row.1.map(|value| Id(value.to_owned()))
            },
            |_| {
                order_calls += 1;
                Order(0)
            },
        )
        .unwrap();
        assert_eq!(result[0].item.0, "root");
        assert_eq!(result[0].children[0].item.0, "child");
        assert_eq!((id_calls, parent_calls, order_calls), (2, 2, 2));
    }

    #[test]
    fn map_preserves_sibling_order_and_calls_parent_after_children() {
        let root = forest(
            vec![
                record(1, None, 0),
                record(3, Some(1), 0),
                record(2, Some(1), 0),
                record(4, Some(2), 0),
            ],
            3,
        )
        .unwrap()
        .pop()
        .unwrap();
        let mut visited = Vec::new();
        let converted = root
            .try_map(|row, children: Vec<String>| {
                visited.push(row.id);
                Ok::<_, ()>(format!("{}[{}]", row.id, children.join(",")))
            })
            .unwrap();
        assert_eq!(visited, [4, 2, 3, 1]);
        assert_eq!(converted, "1[2[4[]],3[]]");
    }

    #[test]
    fn map_propagates_first_error_and_stops_before_later_siblings_and_parent() {
        let root = forest(
            vec![
                record(1, None, 0),
                record(2, Some(1), 0),
                record(3, Some(1), 0),
            ],
            2,
        )
        .unwrap()
        .pop()
        .unwrap();
        let mut visited = Vec::new();
        let expected = String::from("调用方的转换失败");
        let converted = root.try_map(|row, _: Vec<u32>| {
            visited.push(row.id);
            if row.id == 2 {
                Err(expected.clone())
            } else {
                Ok(row.id)
            }
        });
        assert_eq!(converted, Err(expected));
        assert_eq!(visited, [2]);
    }

    #[test]
    fn deep_chain_builds_and_converts_with_explicit_stacks() {
        const DEPTH: u32 = 4_096;
        let records = (1..=DEPTH)
            .rev()
            .map(|id| record(id, (id > 1).then_some(id - 1), 0))
            .collect();
        let root = forest(records, DEPTH as usize).unwrap().pop().unwrap();
        let count = root
            .try_map(|_, children: Vec<usize>| Ok::<_, ()>(1 + children.into_iter().sum::<usize>()))
            .unwrap();
        assert_eq!(count, DEPTH as usize);
    }
}

mod concurrency {
    use std::{
        panic::catch_unwind,
        sync::{Arc, Barrier},
        thread,
    };

    use axutils_core::concurrency::{AdmissionError, KeyedAdmission};

    use crate::measure_allocs;

    #[test]
    fn clones_share_capacity_and_duplicate_keys_take_priority() {
        let admission = KeyedAdmission::new(2);
        assert_eq!(admission.capacity(), 2);
        assert_eq!(admission.active_count(), 0);

        let other_owner = admission.clone();
        let first = admission.try_enter("Record").unwrap();
        let second = other_owner.try_enter(String::from("record")).unwrap();
        assert_eq!(admission.active_count(), 2);
        assert_eq!(
            other_owner.try_enter("Record").unwrap_err(),
            AdmissionError::Busy
        );
        assert_eq!(
            admission.try_enter("other").unwrap_err(),
            AdmissionError::Full
        );
        drop(first);
        assert_eq!(admission.active_count(), 1);
        let replacement = other_owner.try_enter("Record").unwrap();
        drop((replacement, second));
        assert_eq!(admission.active_count(), 0);
        assert!(admission.try_enter("other").is_ok());
    }

    #[test]
    fn zero_capacity_rejects_new_keys_and_separate_instances_are_independent() {
        assert_eq!(
            KeyedAdmission::new(0).try_enter("").unwrap_err(),
            AdmissionError::Full
        );
        let first = KeyedAdmission::new(1);
        let second = KeyedAdmission::new(1);
        let first_permit = first.try_enter("").unwrap();
        let second_permit = second.try_enter("").unwrap();
        drop(first);
        drop(first_permit);
        drop(second_permit);
        assert!(second.try_enter("").is_ok());
    }

    #[test]
    fn rejections_perform_zero_heap_allocations() {
        let zero = KeyedAdmission::new(0);
        let (res_zero, allocs_zero) = measure_allocs(|| zero.try_enter("any-key"));
        assert_eq!(res_zero.unwrap_err(), AdmissionError::Full);
        assert_eq!(allocs_zero, 0, "零容量拒绝不应产生堆分配");

        let admission = KeyedAdmission::new(1);
        let _held = admission.try_enter("occupied-key").unwrap();

        let (res_busy, allocs_busy) = measure_allocs(|| admission.try_enter("occupied-key"));
        assert_eq!(res_busy.unwrap_err(), AdmissionError::Busy);
        assert_eq!(allocs_busy, 0, "同键 Busy 拒绝不应产生堆分配");

        let (res_full, allocs_full) = measure_allocs(|| admission.try_enter("another-key"));
        assert_eq!(res_full.unwrap_err(), AdmissionError::Full);
        assert_eq!(allocs_full, 0, "满额 Full 拒绝不应产生堆分配");
    }

    #[test]
    fn generic_key_and_ref_entry_work_with_zero_alloc_rejection() {
        #[derive(Clone, Debug, Eq, PartialEq, Hash)]
        struct TenantKey(String);

        let admission = KeyedAdmission::<TenantKey>::with_key_type(1);
        let k1 = TenantKey(String::from("tenant-1"));
        let k2 = TenantKey(String::from("tenant-2"));

        let permit = admission.try_enter_ref(&k1).unwrap();
        let (busy, busy_allocs) = measure_allocs(|| admission.try_enter_ref(&k1));
        assert_eq!(busy.unwrap_err(), AdmissionError::Busy);
        assert_eq!(busy_allocs, 0);

        let (full, full_allocs) = measure_allocs(|| admission.try_enter_ref(&k2));
        assert_eq!(full.unwrap_err(), AdmissionError::Full);
        assert_eq!(full_allocs, 0);

        drop(permit);
        assert!(admission.try_enter(k2).is_ok());
    }

    #[test]
    fn one_competing_thread_owns_the_same_key_until_all_contenders_finish() {
        let admission = KeyedAdmission::new(8);
        let start = Arc::new(Barrier::new(8));
        let attempted = Arc::new(Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let admission = admission.clone();
                let start = Arc::clone(&start);
                let attempted = Arc::clone(&attempted);
                thread::spawn(move || {
                    start.wait();
                    let result = admission.try_enter("shared");
                    attempted.wait();
                    match result {
                        Ok(_permit) => true,
                        Err(error) => {
                            assert_eq!(error, AdmissionError::Busy);
                            false
                        }
                    }
                })
            })
            .collect();
        let winners = workers
            .into_iter()
            .map(|worker| usize::from(worker.join().unwrap()))
            .sum::<usize>();
        assert_eq!(winners, 1);
        assert_eq!(admission.active_count(), 0);
        assert!(admission.try_enter("shared").is_ok());
    }

    #[test]
    fn different_keys_compete_for_a_shared_total_limit() {
        let admission = KeyedAdmission::new(3);
        let start = Arc::new(Barrier::new(8));
        let attempted = Arc::new(Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|id| {
                let admission = admission.clone();
                let start = Arc::clone(&start);
                let attempted = Arc::clone(&attempted);
                thread::spawn(move || {
                    start.wait();
                    let result = admission.try_enter(id.to_string());
                    attempted.wait();
                    match result {
                        Ok(_permit) => true,
                        Err(error) => {
                            assert_eq!(error, AdmissionError::Full);
                            false
                        }
                    }
                })
            })
            .collect();
        let winners = workers
            .into_iter()
            .map(|worker| usize::from(worker.join().unwrap()))
            .sum::<usize>();
        assert_eq!(winners, 3);
        assert_eq!(admission.active_count(), 0);
    }

    #[test]
    fn high_concurrency_multi_shard_stress_never_exceeds_capacity_or_leaks() {
        let admission = KeyedAdmission::new(12);
        let workers: Vec<_> = (0..8usize)
            .map(|tid| {
                let admission = admission.clone();
                thread::spawn(move || {
                    for iter in 0..500usize {
                        let key = format!("k-{}", (tid * 17 + iter) % 32);
                        if let Ok(permit) = admission.try_enter(key.as_str()) {
                            assert!(admission.active_count() <= 12);
                            if iter % 7 == 0 {
                                thread::yield_now();
                            }
                            drop(permit);
                        }
                    }
                })
            })
            .collect();

        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(admission.active_count(), 0);
    }

    #[test]
    fn early_error_and_unwind_release_the_key_without_poisoning_state() {
        fn failing_operation(admission: &KeyedAdmission) -> Result<(), &'static str> {
            let _permit = admission.try_enter("operation").unwrap();
            Err("operation failed")
        }

        let admission = KeyedAdmission::new(1);
        assert_eq!(failing_operation(&admission), Err("operation failed"));
        assert!(admission.try_enter("operation").is_ok());
        assert!(
            catch_unwind(|| {
                let _permit = admission.try_enter("operation").unwrap();
                panic!("operation panicked");
            })
            .is_err()
        );
        assert_eq!(admission.active_count(), 0);
        assert!(admission.try_enter("operation").is_ok());
    }

    #[test]
    fn debug_and_errors_do_not_expose_keys() {
        let sensitive = "private-business-key";
        let admission = KeyedAdmission::new(1);
        let permit = admission.try_enter(sensitive).unwrap();
        let error = admission.try_enter(sensitive).unwrap_err();
        assert!(!format!("{admission:?}").contains(sensitive));
        assert!(!format!("{permit:?}").contains(sensitive));
        assert!(!format!("{error:?} {error}").contains(sensitive));
    }
}

mod path {
    use std::path::{Path, PathBuf};

    use axutils_core::path;

    #[test]
    fn detects_absolute_and_relative_paths() {
        let current_dir = std::env::current_dir().expect("当前目录应可用");
        assert!(path::is_absolute(current_dir));
        assert!(!path::is_absolute(Path::new("relative/path")));
        assert!(!path::is_absolute(Path::new("./relative/path")));
    }

    #[test]
    fn returns_current_working_directory_and_executable_path() {
        let current_dir = path::current_dir().expect("当前目录应可用");
        assert!(!current_dir.as_os_str().is_empty());
        assert!(current_dir.is_absolute());
        assert_eq!(current_dir, std::env::current_dir().unwrap());

        let executable = path::executable_path().expect("可执行文件路径应可用");
        assert!(!executable.as_os_str().is_empty());
        assert!(executable.is_absolute());
        assert_eq!(executable, std::env::current_exe().unwrap());
    }

    #[test]
    fn joins_and_normalizes_relative_and_parent_components() {
        assert_eq!(
            path::join(["project", "src", ".", "..", "README.md"]),
            PathBuf::from("project").join("README.md")
        );
        assert_eq!(
            path::join(["..", "..", "src"]),
            PathBuf::from("..").join("..").join("src")
        );
        assert_eq!(
            path::normalize("a/b/../c/./d"),
            PathBuf::from("a").join("c").join("d")
        );
        assert_eq!(path::normalize(""), PathBuf::from("."));
        assert_eq!(path::normalize("./a/.."), PathBuf::from("."));
    }

    #[test]
    fn does_not_escape_an_absolute_root_and_replaces_on_later_absolute() {
        let current_dir = std::env::current_dir().expect("当前目录应可用");
        let base = current_dir.join("project");
        let expected = current_dir.join("README.md");

        assert_eq!(
            path::join([
                base,
                PathBuf::from("src"),
                PathBuf::from(".."),
                PathBuf::from(".."),
                PathBuf::from("README.md")
            ]),
            expected
        );

        assert_eq!(
            path::join([
                PathBuf::from("ignored"),
                current_dir,
                PathBuf::from("README.md")
            ]),
            expected
        );
    }

    #[cfg(windows)]
    #[test]
    fn does_not_escape_a_root_relative_path() {
        assert_eq!(path::join([r"\.."]), PathBuf::from("\\"));
        assert_eq!(
            path::join([r"\foo", r"..", r"..", r"bar"]),
            PathBuf::from(r"\bar")
        );
    }

    #[test]
    fn empty_input_represents_current_directory() {
        assert_eq!(path::join(std::iter::empty::<&str>()), PathBuf::from("."));
    }

    #[test]
    fn join_within_accepts_contained_relative_and_rejects_escapes() {
        assert_eq!(
            path::join_within("/srv/uploads", "2026/a/../photo.png"),
            Some(PathBuf::from("/srv/uploads").join("2026").join("photo.png"))
        );
        assert_eq!(
            path::join_within("/srv/uploads", ""),
            Some(PathBuf::from("/srv/uploads"))
        );
        assert_eq!(
            path::join_within("/srv/uploads", "./a/.."),
            Some(PathBuf::from("/srv/uploads"))
        );
        assert_eq!(path::join_within("/srv/uploads", "../etc/passwd"), None);
        assert_eq!(
            path::join_within("/srv/uploads", "a/../../etc/passwd"),
            None
        );
        assert_eq!(path::join_within("/srv/uploads", "/etc/passwd"), None);
        #[cfg(windows)]
        {
            assert_eq!(path::join_within(r"C:\uploads", r"\Windows"), None);
            assert_eq!(path::join_within(r"C:\uploads", r"D:\secret"), None);
        }
    }
}

mod v410_enhancements {
    use std::{
        panic::{AssertUnwindSafe, catch_unwind},
        sync::{
            Arc, Barrier,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
    };

    use axutils_core::{cell::GlobalCell, tree::TreeNode};

    #[test]
    fn global_cell_sync_singleflight_success_error_panic_and_scoped() {
        let cell: Arc<GlobalCell<u64>> = Arc::new(GlobalCell::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(4));

        // 首次失败后不锁死，后续调用可接棒重试。
        let failed: Result<Arc<u64>, &'static str> = cell.get_or_try_init(|| Err("init_failed"));
        assert_eq!(failed, Err("init_failed"));
        assert!(!cell.is_initialized());

        // panic 后门闩复位，不锁死。
        let panicked = catch_unwind(AssertUnwindSafe(|| {
            let _: Result<Arc<u64>, ()> = cell.get_or_try_init(|| panic!("boom"));
        }));
        assert!(panicked.is_err());
        assert!(!cell.is_initialized());

        // 4 线程并发竞争，仅执行 1 次 init。
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let cell = Arc::clone(&cell);
                let calls = Arc::clone(&calls);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    cell.get_or_try_init(|| -> Result<u64, ()> {
                        calls.fetch_add(1, Ordering::SeqCst);
                        thread::sleep(std::time::Duration::from_millis(10));
                        Ok(99)
                    })
                    .unwrap()
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        for item in &results {
            assert_eq!(**item, 99);
            assert!(Arc::ptr_eq(item, &results[0]));
        }

        // 局部作用域覆盖存在时，get_or_try_init 直接命中局部值且不调用 init。
        cell.with_scoped(777, || {
            let v = cell
                .get_or_try_init(|| -> Result<u64, ()> { panic!("should not run") })
                .unwrap();
            assert_eq!(*v, 777);
        });

        // 同步与异步单飞混合竞争：同步领导者完成后应唤醒异步等待者并共享同一实例。
        use std::{
            future::Future,
            pin::pin,
            task::{Context, Poll, Waker},
        };
        let mixed: Arc<GlobalCell<u64>> = Arc::new(GlobalCell::new());
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let m_sync = Arc::clone(&mixed);
        let e_sync = Arc::clone(&entered);
        let r_sync = Arc::clone(&release);
        let sync_thread = thread::spawn(move || {
            m_sync
                .get_or_try_init(|| -> Result<u64, ()> {
                    e_sync.wait();
                    r_sync.wait();
                    Ok(555)
                })
                .unwrap()
        });
        entered.wait();

        let mut async_fut = pin!(mixed.get_or_try_init_async(|| async { Ok::<_, ()>(999) }));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(matches!(async_fut.as_mut().poll(&mut cx), Poll::Pending));
        release.wait();
        let sync_val = sync_thread.join().unwrap();
        let async_val = match async_fut.as_mut().poll(&mut cx) {
            Poll::Ready(Ok(v)) => v,
            other => panic!("expected Ready(Ok(555)), got {other:?}"),
        };
        assert_eq!(*sync_val, 555);
        assert!(Arc::ptr_eq(&sync_val, &async_val));
    }

    #[test]
    fn tree_node_preorder_flatten_and_try_visit_with_short_circuit() {
        let root = TreeNode {
            item: 1,
            children: vec![
                TreeNode {
                    item: 2,
                    children: vec![TreeNode {
                        item: 4,
                        children: vec![],
                    }],
                },
                TreeNode {
                    item: 3,
                    children: vec![TreeNode {
                        item: 5,
                        children: vec![],
                    }],
                },
            ],
        };

        let mut seen = Vec::new();
        root.try_visit_preorder(|item, depth| {
            seen.push((*item, depth));
            Ok::<_, ()>(())
        })
        .unwrap();
        assert_eq!(seen, vec![(1, 0), (2, 1), (4, 2), (3, 1), (5, 2)]);

        let mut stopped = Vec::new();
        let err = root
            .try_visit_preorder(|item, depth| {
                stopped.push((*item, depth));
                if *item == 4 { Err("stop") } else { Ok(()) }
            })
            .unwrap_err();
        assert_eq!(err, "stop");
        assert_eq!(stopped, vec![(1, 0), (2, 1), (4, 2)]);

        assert_eq!(root.into_preorder(), vec![1, 2, 4, 3, 5]);
    }
}
