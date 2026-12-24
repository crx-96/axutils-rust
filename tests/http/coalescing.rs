use super::*;

#[test]
fn sync_single_flight_merges_concurrent_safe_requests() {
    use std::sync::Barrier;

    let (address, server) = spawn_server(vec![TestResponse {
        status: 200,
        body: b"shared",
        delay: Duration::from_millis(40),
    }]);
    let client = Arc::new(client(&address));
    let start_barrier = Arc::new(Barrier::new(4));
    let mut workers = Vec::new();
    for _ in 0..4 {
        let client = Arc::clone(&client);
        let barrier = Arc::clone(&start_barrier);
        workers.push(thread::spawn(move || {
            barrier.wait();
            client
                .execute(HttpRequest::new(HttpMethod::Get, "/same").expect("request"))
                .expect("response")
        }));
    }
    for worker in workers {
        let response = worker.join().expect("worker");
        assert_eq!(response.body(), b"shared");
    }
    server.join().expect("server thread");
}

#[test]
fn in_flight_capacity_bypasses_new_keys_without_blocking_existing_request() {
    let (address, mut server) =
        GatedServer::spawn("/first", b"first", vec![("/second", b"second")]);
    let policy = DeduplicationPolicy::in_flight(1).expect("in-flight policy");
    let config = HttpConfig::builder()
        .base_url(&address)
        .expect("base URL")
        .deduplication_policy(policy)
        .build()
        .expect("config");
    let client = Arc::new(HttpClient::new(config).expect("client"));
    let first_client = Arc::clone(&client);
    let first = thread::spawn(move || {
        first_client
            .execute(HttpRequest::new(HttpMethod::Get, "/first").expect("request"))
            .expect("first response")
    });

    // 确认 /first 已在服务端阻塞处理中（且已占用唯一 in_flight 槽位），再发不同键 /second。
    assert_eq!(server.wait_gated_arrived(Duration::from_secs(2)), "/first");

    #[cfg(feature = "tracing")]
    let second = {
        use std::io::Write;
        use tracing::{Level, callsite, subscriber};
        use tracing_subscriber::fmt::writer::MakeWriter;

        #[derive(Clone)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl Write for Capture {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0
                    .lock()
                    .expect("capture lock")
                    .extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl<'a> MakeWriter<'a> for Capture {
            type Writer = Self;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let capture = Arc::new(Mutex::new(Vec::new()));
        let sub = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_target(true)
            .with_max_level(Level::DEBUG)
            .with_writer(Capture(Arc::clone(&capture)))
            .finish();
        let response = subscriber::with_default(sub, || {
            // 并发测试进程中其他无 subscriber 用例可能刚注册 callsite，刷新兴趣缓存确保本作用域必捕获事件。
            callsite::rebuild_interest_cache();
            client
                .execute(HttpRequest::new(HttpMethod::Get, "/second").expect("request"))
                .expect("capacity-bypassed response")
        });
        let log = String::from_utf8(capture.lock().expect("capture lock").clone())
            .expect("utf8 tracing log");
        assert!(
            log.contains(r#"outcome="capacity_bypass""#)
                || log.contains(r#"outcome = "capacity_bypass""#),
            "expected capacity_bypass dispatch event while /first holds slot 1/1, got:\n{log}"
        );
        response
    };

    #[cfg(not(feature = "tracing"))]
    let second = client
        .execute(HttpRequest::new(HttpMethod::Get, "/second").expect("request"))
        .expect("capacity-bypassed response");

    // /second 必须在 /first 放行之前就已经独立完成并返回自身正文。
    assert_eq!(second.body(), b"second");
    server.release_gated();
    let first = first.join().expect("first worker");
    assert_eq!(first.body(), b"first");
    server.finish();
}

#[test]
fn coalescing_key_includes_headers_and_get_bodies_are_not_default_repeatable() {
    let (address, server) = spawn_server(vec![
        TestResponse {
            status: 200,
            body: b"one",
            delay: Duration::from_millis(20),
        },
        TestResponse {
            status: 200,
            body: b"two",
            delay: Duration::from_millis(20),
        },
    ]);
    let shared_client = Arc::new(client(&address));
    let first_client = Arc::clone(&shared_client);
    let first = thread::spawn(move || {
        first_client
            .execute(
                HttpRequest::new(HttpMethod::Get, "/headers")
                    .expect("request")
                    .with_header("x-variant", "one")
                    .expect("header"),
            )
            .expect("response")
    });
    let second_client = Arc::clone(&shared_client);
    let second = thread::spawn(move || {
        second_client
            .execute(
                HttpRequest::new(HttpMethod::Get, "/headers")
                    .expect("request")
                    .with_header("x-variant", "two")
                    .expect("header"),
            )
            .expect("response")
    });
    let bodies = [first.join().expect("first"), second.join().expect("second")]
        .map(|response| response.body().to_vec());
    assert!(bodies.iter().any(|body| body == b"one"));
    assert!(bodies.iter().any(|body| body == b"two"));
    server.join().expect("server thread");

    let (address, server) = spawn_server(vec![
        TestResponse {
            status: 200,
            body: b"body-one",
            delay: Duration::from_millis(20),
        },
        TestResponse {
            status: 200,
            body: b"body-two",
            delay: Duration::from_millis(20),
        },
    ]);
    let client = Arc::new(client(&address));
    let mut workers = Vec::new();
    for body in [b"one".to_vec(), b"two".to_vec()] {
        let client = Arc::clone(&client);
        workers.push(thread::spawn(move || {
            client
                .execute(
                    HttpRequest::new(HttpMethod::Get, "/get-body")
                        .expect("request")
                        .with_body(body)
                        .expect("body"),
                )
                .expect("response")
        }));
    }
    for worker in workers {
        assert!(worker.join().expect("worker").is_success());
    }
    server.join().expect("server thread");
}

#[test]
fn completed_cache_requires_explicit_ttl_and_expires() {
    let (address, server) = spawn_server(vec![
        TestResponse {
            status: 200,
            body: b"first",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"second",
            delay: Duration::ZERO,
        },
    ]);
    let policy = DeduplicationPolicy::with_completed_ttl(Duration::from_millis(30), 8, 4, 1024)
        .expect("cache policy");
    let config = HttpConfig::builder()
        .base_url(&address)
        .expect("base URL")
        .deduplication_policy(policy)
        .build()
        .expect("config");
    let client = HttpClient::new(config).expect("client");
    let request = || HttpRequest::new(HttpMethod::Get, "/cached").expect("request");
    assert_eq!(client.execute(request()).expect("first").body(), b"first");
    assert_eq!(client.execute(request()).expect("cached").body(), b"first");
    thread::sleep(Duration::from_millis(50));
    assert_eq!(
        client.execute(request()).expect("expired").body(),
        b"second"
    );
    server.join().expect("server thread");
}

#[test]
fn completed_cache_evicts_by_entry_and_body_budgets() {
    // 1. 仅按条数上限逐出（正文总字节远小于 1024，且恰等 2 条边界保留两项）。
    let (address, server) = spawn_server(vec![
        TestResponse {
            status: 200,
            body: b"a",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"b",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"c",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"a2",
            delay: Duration::ZERO,
        },
    ]);
    let policy = DeduplicationPolicy::with_completed_ttl(Duration::from_secs(30), 8, 2, 1024)
        .expect("entry-limit policy");
    let client = HttpClient::new(
        HttpConfig::builder()
            .base_url(&address)
            .expect("base URL")
            .deduplication_policy(policy)
            .build()
            .expect("config"),
    )
    .expect("client");

    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/a").expect("req"))
            .expect("a")
            .body(),
        b"a"
    );
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b").expect("req"))
            .expect("b")
            .body(),
        b"b"
    );
    // 恰等条数上限（2/2）：两项均命中缓存，不触发额外网络请求。
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/a").expect("req"))
            .expect("a cached")
            .body(),
        b"a"
    );
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b").expect("req"))
            .expect("b cached")
            .body(),
        b"b"
    );
    // 第 3 条仅按条数上限逐出最早插入的 /a，/b 仍保留。
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/c").expect("req"))
            .expect("c")
            .body(),
        b"c"
    );
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b").expect("req"))
            .expect("b still cached")
            .body(),
        b"b"
    );
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/a").expect("req"))
            .expect("a evicted")
            .body(),
        b"a2"
    );
    server.join().expect("entry-limit server");

    // 2. 仅按字节预算逐出 + 恰等字节边界 + 超大单项不入缓存且不污染已有项。
    let (address, server) = spawn_server(vec![
        TestResponse {
            status: 200,
            body: b"123",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"456",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"1234567",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"7654321",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"7890",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"r1",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"r2",
            delay: Duration::ZERO,
        },
    ]);
    let policy = DeduplicationPolicy::with_completed_ttl(Duration::from_secs(30), 8, 8, 6)
        .expect("byte-limit policy");
    let client = HttpClient::new(
        HttpConfig::builder()
            .base_url(&address)
            .expect("base URL")
            .deduplication_policy(policy)
            .build()
            .expect("config"),
    )
    .expect("client");

    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b1").expect("req"))
            .expect("b1")
            .body(),
        b"123"
    );
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b2").expect("req"))
            .expect("b2")
            .body(),
        b"456"
    );
    // 恰等字节上限（3 + 3 = 6）：两项均保留。
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b1").expect("req"))
            .expect("b1 cached")
            .body(),
        b"123"
    );
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b2").expect("req"))
            .expect("b2 cached")
            .body(),
        b"456"
    );
    // 单项 7B > 6B：直接返回但不缓存，且不逐出 /b1 和 /b2。
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/oversize").expect("req"))
            .expect("oversize 1")
            .body(),
        b"1234567"
    );
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/oversize").expect("req"))
            .expect("oversize 2 not cached")
            .body(),
        b"7654321"
    );
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b1").expect("req"))
            .expect("b1 intact")
            .body(),
        b"123"
    );
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b2").expect("req"))
            .expect("b2 intact")
            .body(),
        b"456"
    );
    // 写入 4B 需逐出 /b1(3B) 与 /b2(3B) 方可满足 <= 6B 预算。
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b3").expect("req"))
            .expect("b3")
            .body(),
        b"7890"
    );
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b1").expect("req"))
            .expect("b1 evicted")
            .body(),
        b"r1"
    );
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b2").expect("req"))
            .expect("b2 evicted")
            .body(),
        b"r2"
    );
    server.join().expect("byte-limit server");
}

#[test]
fn completed_cache_hit_does_not_renew_ttl_and_reinsert_updates_eviction_order() {
    let (address, server) = spawn_server(vec![
        TestResponse {
            status: 200,
            body: b"a1",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"b1",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"a2",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"c1",
            delay: Duration::ZERO,
        },
        TestResponse {
            status: 200,
            body: b"b2",
            delay: Duration::ZERO,
        },
    ]);
    let short_ttl = DeduplicationPolicy::with_completed_ttl(Duration::from_millis(60), 8, 2, 1024)
        .expect("short ttl");
    let long_ttl = DeduplicationPolicy::with_completed_ttl(Duration::from_secs(30), 8, 2, 1024)
        .expect("long ttl");
    let client = HttpClient::new(
        HttpConfig::builder()
            .base_url(&address)
            .expect("base URL")
            .deduplication_policy(long_ttl.clone())
            .build()
            .expect("config"),
    )
    .expect("client");

    let req_a = || {
        HttpRequest::new(HttpMethod::Get, "/a")
            .expect("req a")
            .with_deduplication_policy(short_ttl.clone())
    };
    let inserted_at = Instant::now();
    assert_eq!(client.execute(req_a()).expect("a1").body(), b"a1");
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b").expect("req b"))
            .expect("b1")
            .body(),
        b"b1"
    );
    // TTL 中段命中 /a 不续期；超过原 60ms TTL 后必须过期并回源重插。
    thread::sleep(Duration::from_millis(25));
    assert_eq!(
        client.execute(req_a()).expect("a1 mid-ttl hit").body(),
        b"a1"
    );
    thread::sleep(Duration::from_millis(55));
    assert!(
        inserted_at.elapsed() >= Duration::from_millis(60),
        "elapsed time must pass the original 60ms TTL"
    );
    // /a 过期后重新插入并排到 /b 之后（此时缓存满 2 条：顺序为 /b -> /a）。
    assert_eq!(
        client.execute(req_a()).expect("a2 reinserted").body(),
        b"a2"
    );
    // 插入 /c 逐出最早项 /b，最新重插的 /a 仍命中缓存（a2），/b 需回源（b2）。
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/c").expect("req c"))
            .expect("c1")
            .body(),
        b"c1"
    );
    assert_eq!(
        client.execute(req_a()).expect("a2 still cached").body(),
        b"a2"
    );
    assert_eq!(
        client
            .execute(HttpRequest::new(HttpMethod::Get, "/b").expect("req b"))
            .expect("b2 evicted")
            .body(),
        b"b2"
    );
    server.join().expect("reinsert order server");
}

#[cfg(feature = "http-async")]
#[tokio::test]
async fn async_single_flight_merges_safe_requests() {
    let (address, server) = spawn_server(vec![TestResponse {
        status: 200,
        body: b"async-shared",
        delay: Duration::from_millis(40),
    }]);
    let client = Arc::new(client(&address));
    let mut tasks = Vec::new();
    for _ in 0..3 {
        let client = Arc::clone(&client);
        tasks.push(tokio::spawn(async move {
            client
                .execute_async(HttpRequest::new(HttpMethod::Get, "/async-same").expect("request"))
                .await
                .expect("response")
        }));
    }
    for task in tasks {
        assert_eq!(task.await.expect("task").body(), b"async-shared");
    }
    server.join().expect("server thread");
}

#[cfg(feature = "http-async")]
#[tokio::test]
async fn follower_timeout_does_not_cancel_a_longer_leader() {
    use tokio::task;

    let (address, mut server) = GatedServer::spawn(
        "/follower-timeout",
        b"shared-after-follower-timeout",
        vec![],
    );
    let client = Arc::new(client(&address));
    let leader_client = Arc::clone(&client);
    let leader = task::spawn(async move {
        leader_client
            .execute_async(
                HttpRequest::new(HttpMethod::Get, "/follower-timeout")
                    .expect("request")
                    .with_timeout(Duration::from_secs(2))
                    .expect("leader timeout"),
            )
            .await
    });

    // 等服务端明确收到 leader 请求后再发起短超时 follower，彻底消除盲 sleep。
    let arrived = task::spawn_blocking(move || {
        let path = server.wait_gated_arrived(Duration::from_secs(2));
        (path, server)
    });
    let (path, server) = tokio_time::timeout(Duration::from_secs(3), arrived)
        .await
        .expect("leader arrival timeout")
        .expect("leader arrival join");
    assert_eq!(path, "/follower-timeout");

    let follower = client
        .execute_async(
            HttpRequest::new(HttpMethod::Get, "/follower-timeout")
                .expect("request")
                .with_timeout(Duration::from_millis(25))
                .expect("follower timeout"),
        )
        .await
        .expect_err("follower should time out independently");
    assert_eq!(follower, HttpError::CoalescedWaitTimeout);

    server.release_gated();
    let leader_response = leader.await.expect("leader task").expect("leader response");
    assert_eq!(leader_response.body(), b"shared-after-follower-timeout");
    server.finish();
}

#[cfg(feature = "http-async")]
#[tokio::test]
async fn cancelled_leader_publishes_coalesced_cancellation_to_follower() {
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};
    use tokio::task;

    let (address, mut server) =
        GatedServer::spawn("/leader-cancel", b"leader-was-cancelled", vec![]);
    let client = Arc::new(client(&address));
    let leader_client = Arc::clone(&client);
    let leader = task::spawn(async move {
        leader_client
            .execute_async(HttpRequest::new(HttpMethod::Get, "/leader-cancel").expect("request"))
            .await
    });

    // 确认 leader 已经登记 in_flight 并到达服务端门控点。
    let arrived = task::spawn_blocking(move || {
        let path = server.wait_gated_arrived(Duration::from_secs(2));
        (path, server)
    });
    let (path, server) = tokio_time::timeout(Duration::from_secs(3), arrived)
        .await
        .expect("leader arrival timeout")
        .expect("leader arrival join");
    assert_eq!(path, "/leader-cancel");

    // 对 follower future 执行首次手动 poll，确认返回 Pending（已登记 follower 通知）后再 abort leader。
    let mut follower_fut = pin!(
        client.execute_async(HttpRequest::new(HttpMethod::Get, "/leader-cancel").expect("request"))
    );
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    assert!(
        matches!(follower_fut.as_mut().poll(&mut cx), Poll::Pending),
        "follower future must attach to in-flight leader and yield Pending on first poll"
    );

    leader.abort();
    assert!(
        leader
            .await
            .expect_err("leader should be cancelled")
            .is_cancelled()
    );
    assert_eq!(
        follower_fut
            .await
            .expect_err("follower should receive cancellation"),
        HttpError::CoalescedRequestCancelled
    );
    server.finish();
}
