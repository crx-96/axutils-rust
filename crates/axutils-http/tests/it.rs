//! `axutils-http` 单集成测试套件：覆盖零依赖领域类型、正交同步/异步客户端、自定义 CA HTTPS、
//! 跨源重定向敏感头剥离、重试+Jitter、16 分片单飞合并与 Leader 取消优雅恢复、`global` 隔离与脱敏观测。

use std::{error::Error as _, time::Duration};

use axutils_core::error::{ErrorCategory, ErrorMeta};
use axutils_http::{
    DeduplicationMode, DeduplicationPolicy, HttpError, HttpHeaders, HttpMethod, HttpRequestOptions,
    HttpTransportErrorKind, MethodToken, RetryPolicy, StatusBitmap,
};

#[test]
fn domain_types_error_meta_bitmap_jitter_and_redaction_contracts_hold() {
    // 1. 校验 HttpError 全部变体的 ErrorMeta 分类、错误码、可重试语义与零 source 脱敏契约。
    let cases = [
        (
            HttpError::InvalidConfig { field: "backoff" },
            ErrorCategory::Config,
            "http_invalid_config",
            false,
            false,
        ),
        (
            HttpError::InvalidRequest { field: "method" },
            ErrorCategory::InvalidInput,
            "http_invalid_request",
            false,
            false,
        ),
        (
            HttpError::InvalidUrl,
            ErrorCategory::InvalidInput,
            "http_invalid_url",
            false,
            false,
        ),
        (
            HttpError::InvalidHeaderName,
            ErrorCategory::InvalidInput,
            "http_invalid_header_name",
            false,
            false,
        ),
        (
            HttpError::InvalidHeaderValue,
            ErrorCategory::InvalidInput,
            "http_invalid_header_value",
            false,
            false,
        ),
        (
            HttpError::HeaderLimitExceeded,
            ErrorCategory::InvalidInput,
            "http_header_limit_exceeded",
            false,
            false,
        ),
        (
            HttpError::DuplicateSensitiveHeader,
            ErrorCategory::InvalidInput,
            "http_duplicate_sensitive_header",
            false,
            false,
        ),
        (
            HttpError::RequestBodyTooLarge { limit: 1024 },
            ErrorCategory::InvalidInput,
            "http_request_body_too_large",
            false,
            false,
        ),
        (
            HttpError::ResponseTooLarge { limit: 2048 },
            ErrorCategory::Codec,
            "http_response_too_large",
            false,
            false,
        ),
        (
            HttpError::InvalidUtf8,
            ErrorCategory::Codec,
            "http_invalid_utf8",
            false,
            false,
        ),
        (
            HttpError::JsonSerialize,
            ErrorCategory::Codec,
            "http_json_serialize",
            false,
            false,
        ),
        (
            HttpError::QuerySerialize,
            ErrorCategory::Codec,
            "http_query_serialize",
            false,
            false,
        ),
        (
            HttpError::FormSerialize,
            ErrorCategory::Codec,
            "http_form_serialize",
            false,
            false,
        ),
        (
            HttpError::JsonDeserialize,
            ErrorCategory::Codec,
            "http_json_deserialize",
            false,
            false,
        ),
        (
            HttpError::TooManyRedirects { limit: 3 },
            ErrorCategory::InvalidInput,
            "http_too_many_redirects",
            false,
            false,
        ),
        (
            HttpError::Transport {
                kind: HttpTransportErrorKind::Connection,
                attempts: 1,
                exhausted: false,
            },
            ErrorCategory::Unavailable,
            "http_transport_connection",
            true,
            false,
        ),
        (
            HttpError::Transport {
                kind: HttpTransportErrorKind::Timeout,
                attempts: 2,
                exhausted: true,
            },
            ErrorCategory::Timeout,
            "http_transport_timeout",
            true,
            true,
        ),
        (
            HttpError::Transport {
                kind: HttpTransportErrorKind::Tls,
                attempts: 1,
                exhausted: true,
            },
            ErrorCategory::Auth,
            "http_transport_tls",
            false,
            false,
        ),
        (
            HttpError::Transport {
                kind: HttpTransportErrorKind::Protocol,
                attempts: 1,
                exhausted: true,
            },
            ErrorCategory::Unavailable,
            "http_transport_protocol",
            false,
            false,
        ),
        (
            HttpError::Transport {
                kind: HttpTransportErrorKind::Other,
                attempts: 1,
                exhausted: true,
            },
            ErrorCategory::Unavailable,
            "http_transport_other",
            false,
            false,
        ),
        (
            HttpError::RuntimeRequired,
            ErrorCategory::Config,
            "http_runtime_required",
            false,
            false,
        ),
        (
            HttpError::BlockingInAsyncRuntime,
            ErrorCategory::Config,
            "http_blocking_in_async_runtime",
            false,
            false,
        ),
        (
            HttpError::CoalescedRequestCancelled,
            ErrorCategory::Unavailable,
            "http_coalesced_request_cancelled",
            true,
            false,
        ),
        (
            HttpError::CoalescedWaitTimeout,
            ErrorCategory::Timeout,
            "http_coalesced_wait_timeout",
            true,
            true,
        ),
        (
            HttpError::ClientBuild,
            ErrorCategory::Config,
            "http_client_build",
            false,
            false,
        ),
    ];
    for (err, cat, code, retryable, timeout) in cases {
        assert_eq!(err.category(), cat);
        assert_eq!(err.error_code(), code);
        assert_eq!(err.is_retryable(), retryable);
        assert_eq!(err.is_timeout(), timeout);
        assert!(err.source().is_none());
        assert!(!err.to_string().is_empty());
    }

    // 2. MethodToken 私有构造校验与 HttpMethod 收敛。
    assert_eq!("GET".parse::<HttpMethod>().unwrap(), HttpMethod::Get);
    assert_eq!(HttpMethod::custom("POST").unwrap(), HttpMethod::Post);
    let purge = HttpMethod::custom("PURGE").unwrap();
    assert_eq!(purge.as_str(), "PURGE");
    assert_eq!(format!("{purge}"), "PURGE");
    assert!(!purge.is_idempotent_safe());
    assert!(HttpMethod::Get.is_idempotent_safe());
    assert!(MethodToken::new("").is_err());
    assert!(MethodToken::new("BAD\r\nMETHOD").is_err());
    assert!(MethodToken::new("A".repeat(65)).is_err());

    // 3. StatusBitmap (64B Copy) 与 RetryPolicy (Copy + Jitter + max_attempts/max_retries)。
    fn assert_copy<T: Copy>() {}
    assert_copy::<StatusBitmap>();
    assert_copy::<RetryPolicy>();
    assert_eq!(std::mem::size_of::<StatusBitmap>(), 64);

    let mut bitmap = StatusBitmap::default();
    assert!(bitmap.contains(503));
    assert!(!bitmap.contains(99));
    assert!(!bitmap.contains(600));
    bitmap.set(418, true).unwrap();
    bitmap.set(500, false).unwrap();
    assert!(bitmap.set(99, true).is_err());
    let listed: Vec<u16> = bitmap.iter().collect();
    assert_eq!(listed, vec![408, 418, 425, 429, 502, 503, 504]);
    assert!(format!("{bitmap:?}").contains("418"));

    let policy = RetryPolicy::new()
        .with_max_retries(2)
        .unwrap()
        .with_backoff(Duration::from_millis(100), Duration::from_millis(250))
        .unwrap()
        .with_jitter_ratio(0.25)
        .unwrap()
        .with_retry_status(418, true)
        .unwrap()
        .with_allow_non_idempotent(true);
    assert_eq!(policy.max_retries(), 2);
    assert_eq!(policy.max_attempts(), 3);
    assert_eq!(policy.base_delay(), Duration::from_millis(100));
    assert_eq!(policy.max_delay(), Duration::from_millis(250));
    assert!((policy.jitter_ratio() - 0.25).abs() < 1e-6);
    assert!(policy.allows_non_idempotent());
    assert!(policy.retry_statuses().any(|s| s == 418));
    assert_eq!(
        policy.nominal_delay_for_retry(1),
        Duration::from_millis(100)
    );
    assert_eq!(
        policy.nominal_delay_for_retry(2),
        Duration::from_millis(200)
    );
    assert_eq!(
        policy.nominal_delay_for_retry(3),
        Duration::from_millis(250)
    );
    for _ in 0..32 {
        let sampled = policy.delay_for_retry(1);
        assert!(sampled >= Duration::from_millis(75) && sampled <= Duration::from_millis(100));
    }
    let no_jitter = policy.with_jitter_ratio(0.0).unwrap();
    assert_eq!(no_jitter.delay_for_retry(2), Duration::from_millis(200));
    assert!(policy.with_jitter_ratio(-0.1).is_err());
    assert!(policy.with_jitter_ratio(1.1).is_err());
    assert!(policy.with_jitter_ratio(f64::NAN).is_err());
    assert!(RetryPolicy::new().with_max_attempts(0).is_err());
    assert!(RetryPolicy::new().with_max_attempts(17).is_err());
    assert!(RetryPolicy::new().with_max_retries(16).is_err());
    assert_eq!(RetryPolicy::disabled().max_attempts(), 1);
    assert_eq!(RetryPolicy::disabled().max_retries(), 0);

    // 4. DeduplicationPolicy 与 HttpRequestOptions。
    assert_eq!(
        DeduplicationPolicy::disabled().mode(),
        DeduplicationMode::Disabled
    );
    assert!(!DeduplicationPolicy::disabled().is_enabled());
    assert!(DeduplicationPolicy::in_flight(0).is_err());
    assert!(DeduplicationPolicy::with_completed_ttl(Duration::ZERO, 8, 8, 1024).is_err());
    assert!(DeduplicationPolicy::with_completed_ttl(Duration::from_secs(5), 8, 0, 1024).is_err());
    assert!(DeduplicationPolicy::with_completed_ttl(Duration::from_secs(5), 8, 8, 0).is_err());

    let opts = HttpRequestOptions::new()
        .with_header("Authorization", "Bearer SECRET_OPT_TOKEN")
        .unwrap()
        .append_header("x-tag", "v1")
        .unwrap()
        .with_timeout(Duration::from_secs(5))
        .unwrap()
        .with_max_retries(1)
        .unwrap()
        .with_deduplication_policy(DeduplicationPolicy::disabled());
    assert_eq!(opts.retry_policy().unwrap().max_attempts(), 2);
    assert!(!format!("{opts:?}").contains("SECRET_OPT_TOKEN"));

    // 5. HttpHeaders 敏感头与脱敏 Debug。
    let mut headers = HttpHeaders::new();
    headers.set("X-Custom", "a").unwrap();
    headers.append("x-custom", "b").unwrap();
    assert_eq!(headers.len(), 2);
    headers.set("x-custom", "c").unwrap();
    assert_eq!(headers.len(), 1);
    assert_eq!(headers.get("X-CUSTOM"), Some(&b"c"[..]));
    assert!(headers.remove("x-custom"));
    assert!(headers.is_empty());
    headers
        .append("Authorization", "Bearer SUPER_SECRET")
        .unwrap();
    assert_eq!(
        headers.append("authorization", "Bearer OTHER"),
        Err(HttpError::DuplicateSensitiveHeader)
    );
    assert!(!format!("{headers:?}").contains("SUPER_SECRET"));
    assert_eq!(
        headers.set("Bad Name", "ok"),
        Err(HttpError::InvalidHeaderName)
    );
    assert_eq!(
        headers.set("X-Bad", "line1\r\nInjected: 1"),
        Err(HttpError::InvalidHeaderValue)
    );
}

#[cfg(feature = "sync")]
mod sync_tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{Arc, Barrier},
        thread,
        time::Duration,
    };

    use axutils_http::{
        DeduplicationPolicy, HttpClient, HttpConfig, HttpError, HttpMethod, HttpRequest,
        HttpTransportErrorKind, RetryPolicy,
    };
    use axutils_testkit::{
        http::{GatedHttpServer, HttpMockResponse, HttpMockServer},
        tls::FIXTURE_CA_PEM,
    };

    fn sync_client(base_url: &str) -> HttpClient {
        let config = HttpConfig::builder()
            .base_url(base_url)
            .unwrap()
            .request_timeout(Duration::from_secs(3))
            .unwrap()
            .connect_timeout(Duration::from_secs(1))
            .unwrap()
            .retry_policy(
                RetryPolicy::new()
                    .with_backoff(Duration::from_millis(5), Duration::from_millis(15))
                    .unwrap(),
            )
            .build()
            .unwrap();
        HttpClient::new(config).unwrap()
    }

    #[test]
    fn sync_chained_methods_retries_and_response_limits_work() {
        let server = HttpMockServer::start_sequence(vec![
            HttpMockResponse::status(503, b"retry-1".to_vec()),
            HttpMockResponse::status(503, b"retry-2".to_vec()),
            HttpMockResponse::ok(b"recovered".to_vec()).with_header("X-Echo", "yes"),
        ]);
        let client = sync_client(&server.url()).clone();

        let resp = client
            .get("/health")
            .header("X-Client", "axutils-4")
            .send()
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert!(resp.is_success());
        assert_eq!(resp.attempts(), 3);
        assert_eq!(resp.text().unwrap(), "recovered");
        assert_eq!(resp.header("x-echo"), Some(&b"yes"[..]));
        // 验证 Bytes 零拷贝克隆共享底层内存指针。
        let b1 = resp.bytes();
        let b2 = resp.bytes();
        assert_eq!(b1.as_ptr(), b2.as_ptr());

        // POST 非幂等默认不重试，且 503 作为普通响应返回。
        let post_server = HttpMockServer::start_sequence(vec![HttpMockResponse::status(
            503,
            b"no-retry".to_vec(),
        )]);
        let post_client = sync_client(&post_server.url());
        let post_resp = post_client.post("/submit").body("hello").send().unwrap();
        assert_eq!(post_resp.status(), 503);
        assert_eq!(post_resp.attempts(), 1);
        assert_eq!(post_server.requests()[0].body, b"hello");

        // 响应体超限拦截。
        let big_server =
            HttpMockServer::start_sequence(vec![HttpMockResponse::ok(b"0123456789".to_vec())]);
        let small_client = HttpClient::new(
            HttpConfig::builder()
                .base_url(big_server.url())
                .unwrap()
                .max_response_body_bytes(4)
                .unwrap()
                .build()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            small_client.get("/big").send().unwrap_err(),
            HttpError::ResponseTooLarge { limit: 4 }
        );

        // 退避超过总 deadline 提前超时且 exhausted=false。
        let slow_retry_server =
            HttpMockServer::start_sequence(vec![HttpMockResponse::status(503, b"tmp".to_vec())]);
        let slow_retry_client = HttpClient::new(
            HttpConfig::builder()
                .base_url(slow_retry_server.url())
                .unwrap()
                .request_timeout(Duration::from_millis(40))
                .unwrap()
                .retry_policy(
                    RetryPolicy::new()
                        .with_max_attempts(3)
                        .unwrap()
                        .with_backoff(Duration::from_millis(200), Duration::from_millis(200))
                        .unwrap()
                        .with_jitter_ratio(0.0)
                        .unwrap(),
                )
                .build()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            slow_retry_client.get("/deadline").send().unwrap_err(),
            HttpError::Transport {
                kind: HttpTransportErrorKind::Timeout,
                attempts: 1,
                exhausted: false,
            }
        );

        // 截断响应体归类为 Connection 错误。
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let truncated = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nab");
        });
        let trunc_client = HttpClient::new(
            HttpConfig::builder()
                .retry_policy(RetryPolicy::disabled())
                .build()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            trunc_client
                .get(format!("http://{addr}/cut"))
                .send()
                .unwrap_err(),
            HttpError::Transport {
                kind: HttpTransportErrorKind::Connection,
                attempts: 1,
                exhausted: true,
            }
        );
        truncated.join().unwrap();
    }

    #[test]
    fn sync_tls_custom_ca_enforces_root_and_hostname_verification() {
        let server =
            HttpMockServer::start_tls_handler(|_, _| HttpMockResponse::ok(b"tls-ok".to_vec()));

        // 1. 默认配置（含默认 RetryPolicy max_attempts=3）不信任自签 CA：
        //    Tls 属于确定性不可重试错误，必须立即在首次尝试失败（attempts == 1, exhausted == false）且完全脱敏。
        let retry_default_client = HttpClient::new(HttpConfig::default()).unwrap();
        let secret_url = format!("{}/SENSITIVE_TLS_TOKEN", server.url());
        let err = retry_default_client.get(&secret_url).send().unwrap_err();
        assert_eq!(
            err,
            HttpError::Transport {
                kind: HttpTransportErrorKind::Tls,
                attempts: 1,
                exhausted: false,
            }
        );
        assert!(!err.to_string().contains("SENSITIVE_TLS_TOKEN"));

        let default_client = HttpClient::new(
            HttpConfig::builder()
                .retry_policy(RetryPolicy::disabled())
                .build()
                .unwrap(),
        )
        .unwrap();
        let err_disabled = default_client.get(&secret_url).send().unwrap_err();
        assert_eq!(
            err_disabled,
            HttpError::Transport {
                kind: HttpTransportErrorKind::Tls,
                attempts: 1,
                exhausted: true,
            }
        );

        // 2. 配置自定义根 CA 后访问 https://localhost 成功，访问 IP 字面量因主机名不匹配仍被拒绝。
        let custom_client = HttpClient::new(
            HttpConfig::builder()
                .with_root_ca_pem(FIXTURE_CA_PEM)
                .unwrap()
                .retry_policy(RetryPolicy::disabled())
                .build()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(custom_client.config().custom_root_ca_count(), 1);
        let ok = custom_client
            .get(format!("{}/verified", server.url()))
            .send()
            .unwrap();
        assert_eq!(ok.status(), 200);
        assert_eq!(ok.body(), b"tls-ok");

        let mismatch_err = custom_client
            .get(format!("{}/ip", server.ip_url()))
            .send()
            .unwrap_err();
        assert_eq!(
            mismatch_err,
            HttpError::Transport {
                kind: HttpTransportErrorKind::Tls,
                attempts: 1,
                exhausted: true,
            }
        );
    }

    #[test]
    fn sync_cross_origin_and_redirect_strip_sensitive_headers() {
        // 1. 默认关闭重定向时 302 原样返回。
        let target =
            HttpMockServer::start_handler(|_, _| HttpMockResponse::ok(b"target-ok".to_vec()));
        let target_url = format!("{}/final", target.url());
        let origin = HttpMockServer::start_handler(move |req, _| {
            if req.path == "/bounce" {
                HttpMockResponse::status(302, b"moved".to_vec())
                    .with_header("Location", target_url.clone())
            } else if req.path == "/loop" {
                HttpMockResponse::status(302, b"loop".to_vec()).with_header("Location", "/loop")
            } else {
                HttpMockResponse::ok(b"origin-ok".to_vec())
            }
        });

        let no_redirect = sync_client(&origin.url());
        assert_eq!(no_redirect.get("/bounce").send().unwrap().status(), 302);

        // 2. 开启受控重定向：跨源跳转（端口不同）必须剥离 Authorization/Cookie，保留普通头。
        let redirect_client = HttpClient::new(
            HttpConfig::builder()
                .base_url(origin.url())
                .unwrap()
                .with_default_header("Authorization", "Bearer DEFAULT_SECRET")
                .unwrap()
                .with_default_header("Cookie", "sid=SECRET_SID")
                .unwrap()
                .with_default_header("X-Trace", "keep-me")
                .unwrap()
                .max_redirects(2)
                .unwrap()
                .retry_policy(RetryPolicy::disabled())
                .build()
                .unwrap(),
        )
        .unwrap();

        let final_resp = redirect_client
            .post("/bounce")
            .body("secret-body")
            .send()
            .unwrap();
        assert_eq!(final_resp.status(), 200);
        assert_eq!(final_resp.attempts(), 1);
        assert_eq!(final_resp.body(), b"target-ok");

        let origin_reqs = origin.requests();
        assert_eq!(
            origin_reqs[1].header("authorization"),
            Some("Bearer DEFAULT_SECRET")
        );
        assert_eq!(origin_reqs[1].header("cookie"), Some("sid=SECRET_SID"));

        let target_reqs = target.requests();
        assert_eq!(target_reqs.len(), 1);
        assert_eq!(target_reqs[0].method, "GET");
        assert!(target_reqs[0].body.is_empty());
        assert_eq!(target_reqs[0].header("authorization"), None);
        assert_eq!(target_reqs[0].header("cookie"), None);
        assert_eq!(target_reqs[0].header("x-trace"), Some("keep-me"));

        // 3. 超过 max_redirects 返回 TooManyRedirects。
        assert_eq!(
            redirect_client.get("/loop").send().unwrap_err(),
            HttpError::TooManyRedirects { limit: 2 }
        );

        // 4. 受控重定向不得吞噬外层重试预算：max_attempts = 2 下 302 -> 503 -> 200 正常重试并计 attempts == 2。
        let flaky_target = HttpMockServer::start_sequence(vec![
            HttpMockResponse::status(503, b"busy".to_vec()),
            HttpMockResponse::ok(b"recovered-after-redirect".to_vec()),
        ]);
        let flaky_url = format!("{}/dest", flaky_target.url());
        let flaky_origin = HttpMockServer::start_handler(move |_, _| {
            HttpMockResponse::status(302, b"go".to_vec()).with_header("Location", flaky_url.clone())
        });
        let retry_redir_client = HttpClient::new(
            HttpConfig::builder()
                .base_url(flaky_origin.url())
                .unwrap()
                .max_redirects(2)
                .unwrap()
                .retry_policy(
                    RetryPolicy::new()
                        .with_max_attempts(2)
                        .unwrap()
                        .with_backoff(Duration::from_millis(5), Duration::from_millis(10))
                        .unwrap(),
                )
                .build()
                .unwrap(),
        )
        .unwrap();
        let retried = retry_redir_client.get("/entry").send().unwrap();
        assert_eq!(retried.status(), 200);
        assert_eq!(retried.attempts(), 2);
        assert_eq!(retried.body(), b"recovered-after-redirect");

        // 4. 跨源绝对 URL 请求剥离默认敏感头，保留普通默认头。
        let direct_target = redirect_client
            .get(format!("{}/direct", target.url()))
            .send()
            .unwrap();
        assert_eq!(direct_target.status(), 200);
        let direct_req = &target.requests()[1];
        assert_eq!(direct_req.header("authorization"), None);
        assert_eq!(direct_req.header("cookie"), None);
        assert_eq!(direct_req.header("x-trace"), Some("keep-me"));
    }

    #[test]
    fn sync_sharded_coalescing_capacity_bypass_and_completed_cache_work() {
        // 1. 4 线程并发 GET 合并为单次网络请求。
        let server = HttpMockServer::start_sequence(vec![
            HttpMockResponse::ok(b"shared-payload".to_vec()).with_delay(Duration::from_millis(60)),
        ]);
        let client = sync_client(&server.url());
        let barrier = Arc::new(Barrier::new(4));
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let c = client.clone();
                let b = Arc::clone(&barrier);
                thread::spawn(move || {
                    b.wait();
                    c.get("/same").send().unwrap()
                })
            })
            .collect();
        let responses: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        assert_eq!(server.request_count(), 1);
        let ptr = responses[0].bytes().as_ptr();
        for resp in &responses {
            assert_eq!(resp.body(), b"shared-payload");
            assert_eq!(resp.bytes().as_ptr(), ptr);
        }

        // 2. 跨 16 分片的全局 max_inflight_keys=1 满载绕过，不阻塞其他键。
        let (gated_url, mut gated) =
            GatedHttpServer::spawn("/first", b"first", vec![("/second", b"second")]);
        let capped_client = HttpClient::new(
            HttpConfig::builder()
                .base_url(&gated_url)
                .unwrap()
                .deduplication_policy(DeduplicationPolicy::in_flight(1).unwrap())
                .build()
                .unwrap(),
        )
        .unwrap();
        let first_c = capped_client.clone();
        let first = thread::spawn(move || first_c.get("/first").send().unwrap());
        assert_eq!(gated.wait_gated_arrived(Duration::from_secs(2)), "/first");
        let second = capped_client.get("/second").send().unwrap();
        assert_eq!(second.body(), b"second");
        gated.release_gated();
        assert_eq!(first.join().unwrap().body(), b"first");
        gated.finish();

        // 3. 完成缓存命中、TTL 过期与 Cache-Control: no-store 绕过。
        let cache_server = HttpMockServer::start_sequence(vec![
            HttpMockResponse::ok(b"v1".to_vec()),
            HttpMockResponse::ok(b"v2".to_vec()),
            HttpMockResponse::ok(b"ns1".to_vec()).with_header("Cache-Control", "no-store"),
            HttpMockResponse::ok(b"ns2".to_vec()).with_header("Cache-Control", "no-store"),
        ]);
        let cache_client = HttpClient::new(
            HttpConfig::builder()
                .base_url(cache_server.url())
                .unwrap()
                .deduplication_policy(
                    DeduplicationPolicy::with_completed_ttl(Duration::from_millis(40), 16, 4, 1024)
                        .unwrap(),
                )
                .build()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(cache_client.get("/cached").send().unwrap().body(), b"v1");
        assert_eq!(cache_client.get("/cached").send().unwrap().body(), b"v1");
        thread::sleep(Duration::from_millis(60));
        assert_eq!(cache_client.get("/cached").send().unwrap().body(), b"v2");
        assert_eq!(cache_client.get("/no-store").send().unwrap().body(), b"ns1");
        assert_eq!(cache_client.get("/no-store").send().unwrap().body(), b"ns2");
        assert_eq!(cache_server.request_count(), 4);

        // 4. HttpRequest::builder 与 URL 安全约束。
        assert!(HttpRequest::new(HttpMethod::Get, "http://@example.com/").is_err());
        assert!(HttpRequest::new(HttpMethod::Get, "http://example.com/#frag").is_err());
        assert!(HttpRequest::new(HttpMethod::Get, "//evil.example/path").is_err());
        let built = HttpRequest::builder()
            .method(HttpMethod::Put)
            .url("/items/1")
            .header("x-id", "1")
            .unwrap()
            .body("data")
            .unwrap()
            .timeout(Duration::from_secs(2))
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(built.method(), &HttpMethod::Put);
        assert_eq!(built.body(), Some(&b"data"[..]));
    }

    #[cfg(feature = "json")]
    #[test]
    fn sync_json_query_and_form_builder_work_end_to_end() {
        use serde::{Deserialize, Serialize};

        #[derive(Serialize)]
        struct Search {
            page: u32,
            q: String,
        }
        #[derive(Serialize, Deserialize, Debug, PartialEq)]
        struct Item {
            name: String,
            count: u32,
        }

        let server = HttpMockServer::start_handler(|req, _| {
            if req.path.starts_with("/bad-json") {
                HttpMockResponse::ok(b"not-valid-json".to_vec())
            } else {
                HttpMockResponse::json(200, br#"{"name":"rust","count":4}"#.to_vec())
            }
        });
        let client = sync_client(&server.url());

        let item: Item = client
            .post("/items")
            .query(&Search {
                page: 2,
                q: "http 4".to_owned(),
            })
            .json(&Item {
                name: "req".to_owned(),
                count: 1,
            })
            .send()
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(
            item,
            Item {
                name: "rust".to_owned(),
                count: 4
            }
        );
        let sent = &server.requests()[0];
        assert_eq!(sent.path, "/items?page=2&q=http+4");
        assert_eq!(sent.header("content-type"), Some("application/json"));
        assert!(String::from_utf8_lossy(&sent.body).contains("\"req\""));

        let _ = client
            .post("/form")
            .form(&Search {
                page: 1,
                q: "ok".to_owned(),
            })
            .send()
            .unwrap();
        let form_req = &server.requests()[1];
        assert_eq!(
            form_req.header("content-type"),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(form_req.body, b"page=1&q=ok");

        let bad_err = client
            .get("/bad-json")
            .send()
            .unwrap()
            .json::<Item>()
            .unwrap_err();
        assert_eq!(bad_err, HttpError::JsonDeserialize);
    }
}

#[cfg(feature = "async")]
mod async_tests {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    use axutils_http::{
        AsyncHttpClient, DeduplicationPolicy, HttpConfig, HttpError, HttpMethod, HttpRequest,
        HttpTransportErrorKind, RetryPolicy,
    };
    use axutils_testkit::{
        http::{HttpMockResponse, HttpMockServer},
        tls::FIXTURE_CA_PEM,
    };
    use tokio::time as tokio_time;

    fn async_client(base_url: &str) -> AsyncHttpClient {
        let config = HttpConfig::builder()
            .base_url(base_url)
            .unwrap()
            .request_timeout(Duration::from_secs(3))
            .unwrap()
            .connect_timeout(Duration::from_secs(1))
            .unwrap()
            .retry_policy(
                RetryPolicy::new()
                    .with_backoff(Duration::from_millis(5), Duration::from_millis(15))
                    .unwrap(),
            )
            .build()
            .unwrap();
        AsyncHttpClient::new(config).unwrap()
    }

    #[test]
    fn async_client_outside_tokio_runtime_returns_runtime_required() {
        use std::{
            future::Future,
            pin::pin,
            task::{Context, Poll, Waker},
        };

        let client = AsyncHttpClient::new(HttpConfig::default()).unwrap();
        let fut =
            pin!(client.execute(HttpRequest::new(HttpMethod::Get, "http://127.0.0.1:1/").unwrap()));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(matches!(
            fut.poll(&mut cx),
            Poll::Ready(Err(HttpError::RuntimeRequired))
        ));
    }

    #[cfg(feature = "sync")]
    #[tokio::test(flavor = "current_thread")]
    async fn sync_client_inside_tokio_runtime_returns_blocking_error() {
        use axutils_http::HttpClient;

        let sync = HttpClient::new(HttpConfig::default()).unwrap();
        assert_eq!(
            sync.get("http://127.0.0.1:1/").send().unwrap_err(),
            HttpError::BlockingInAsyncRuntime
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_chained_retries_tls_redirect_and_leader_cancellation_recovery_work() {
        // 1. 重试 503 -> 200 与零拷贝 Bytes。
        let retry_server = HttpMockServer::start_sequence(vec![
            HttpMockResponse::status(503, b"retry".to_vec()),
            HttpMockResponse::ok(b"async-ok".to_vec()),
        ]);
        let client = async_client(&retry_server.url());
        let resp = client.get("/retry").send().await.unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.attempts(), 2);
        assert_eq!(resp.text().unwrap(), "async-ok");

        // 2. 自定义 CA HTTPS 与主机名校验。
        let tls_server =
            HttpMockServer::start_tls_handler(|_, _| HttpMockResponse::ok(b"async-tls".to_vec()));
        let untrusted = AsyncHttpClient::new(
            HttpConfig::builder()
                .retry_policy(RetryPolicy::disabled())
                .build()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            untrusted.get(tls_server.url()).send().await.unwrap_err(),
            HttpError::Transport {
                kind: HttpTransportErrorKind::Connection,
                attempts: 1,
                exhausted: true,
            }
        );
        let trusted = AsyncHttpClient::new(
            HttpConfig::builder()
                .with_root_ca_pem(FIXTURE_CA_PEM)
                .unwrap()
                .retry_policy(RetryPolicy::disabled())
                .build()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            trusted
                .get(format!("{}/ok", tls_server.url()))
                .send()
                .await
                .unwrap()
                .body(),
            b"async-tls"
        );
        assert!(
            trusted
                .get(format!("{}/ip", tls_server.ip_url()))
                .send()
                .await
                .is_err()
        );

        // 3. 跨源重定向剥离敏感头。
        let target = HttpMockServer::start_handler(|_, _| HttpMockResponse::ok(b"b-ok".to_vec()));
        let target_url = format!("{}/dest", target.url());
        let origin = HttpMockServer::start_handler(move |_, _| {
            HttpMockResponse::status(302, b"go".to_vec())
                .with_header("Location", target_url.clone())
        });
        let redir = AsyncHttpClient::new(
            HttpConfig::builder()
                .base_url(origin.url())
                .unwrap()
                .with_default_header("Authorization", "Bearer ASYNC_SECRET")
                .unwrap()
                .with_default_header("Cookie", "k=v")
                .unwrap()
                .with_default_header("X-Keep", "1")
                .unwrap()
                .max_redirects(2)
                .unwrap()
                .retry_policy(RetryPolicy::disabled())
                .build()
                .unwrap(),
        )
        .unwrap();
        let redir_resp = redir.get("/start").send().await.unwrap();
        assert_eq!(redir_resp.body(), b"b-ok");
        assert_eq!(redir_resp.attempts(), 1);
        let dest_req = &target.requests()[0];
        assert_eq!(dest_req.header("authorization"), None);
        assert_eq!(dest_req.header("cookie"), None);
        assert_eq!(dest_req.header("x-keep"), Some("1"));

        // 3b. 异步受控重定向不消耗重试预算：max_attempts = 2 下 302 -> 503 -> 200 正常重试且 attempts == 2。
        let async_flaky_target = HttpMockServer::start_sequence(vec![
            HttpMockResponse::status(503, b"busy".to_vec()),
            HttpMockResponse::ok(b"async-redirect-retry-ok".to_vec()),
        ]);
        let async_flaky_url = format!("{}/dest", async_flaky_target.url());
        let async_flaky_origin = HttpMockServer::start_handler(move |_, _| {
            HttpMockResponse::status(302, b"go".to_vec())
                .with_header("Location", async_flaky_url.clone())
        });
        let async_retry_redir = AsyncHttpClient::new(
            HttpConfig::builder()
                .base_url(async_flaky_origin.url())
                .unwrap()
                .max_redirects(2)
                .unwrap()
                .retry_policy(
                    RetryPolicy::new()
                        .with_max_attempts(2)
                        .unwrap()
                        .with_backoff(Duration::from_millis(5), Duration::from_millis(10))
                        .unwrap(),
                )
                .build()
                .unwrap(),
        )
        .unwrap();
        let async_retried = async_retry_redir.get("/entry").send().await.unwrap();
        assert_eq!(async_retried.status(), 200);
        assert_eq!(async_retried.attempts(), 2);
        assert_eq!(async_retried.body(), b"async-redirect-retry-ok");

        // 4. 异步 single-flight：Leader 被外部 abort 取消后，Follower 优雅接棒重新选举为新 Leader 成功完成！
        let call_counter = std::sync::Arc::new(AtomicUsize::new(0));
        let counter_clone = std::sync::Arc::clone(&call_counter);
        let recovery_server = HttpMockServer::start_handler(move |_, _| {
            let n = counter_clone.fetch_add(1, Ordering::AcqRel);
            if n == 0 {
                // 首个 Leader 请求刻意延迟，给外部 abort 与 Follower 挂载留出窗口。
                HttpMockResponse::ok(b"leader-slow".to_vec()).with_delay(Duration::from_millis(250))
            } else {
                HttpMockResponse::ok(b"follower-recovered".to_vec())
            }
        });
        let recovery_client = AsyncHttpClient::new(
            HttpConfig::builder()
                .base_url(recovery_server.url())
                .unwrap()
                .request_timeout(Duration::from_secs(3))
                .unwrap()
                .deduplication_policy(DeduplicationPolicy::in_flight(16).unwrap())
                .build()
                .unwrap(),
        )
        .unwrap();

        let leader_client = recovery_client.clone();
        let leader = tokio::spawn(async move { leader_client.get("/recover").send().await });
        tokio_time::sleep(Duration::from_millis(25)).await;

        let follower_client = recovery_client.clone();
        let follower = tokio::spawn(async move { follower_client.get("/recover").send().await });
        tokio_time::sleep(Duration::from_millis(25)).await;

        // 取消 Leader Future：AsyncLeaderGuard::drop 必须发布 Cancelled 触发 Follower 接棒！
        leader.abort();
        let _ = leader.await;

        let recovered = follower.await.unwrap().unwrap();
        assert_eq!(recovered.status(), 200);
        assert_eq!(recovered.body(), b"follower-recovered");
        assert!(call_counter.load(Ordering::Acquire) >= 2);
    }

    #[cfg(feature = "json")]
    #[tokio::test(flavor = "current_thread")]
    async fn async_json_query_and_form_work() {
        use serde::{Deserialize, Serialize};

        #[derive(Serialize)]
        struct Q {
            k: &'static str,
        }
        #[derive(Serialize, Deserialize, Debug, PartialEq)]
        struct Resp {
            ok: bool,
        }

        let server = HttpMockServer::start_handler(|_, _| {
            HttpMockResponse::json(200, br#"{"ok":true}"#.to_vec())
        });
        let client = async_client(&server.url());
        let parsed: Resp = client
            .patch("/p")
            .query(&Q { k: "v" })
            .json(&Resp { ok: true })
            .send()
            .await
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(parsed, Resp { ok: true });
        assert_eq!(server.requests()[0].path, "/p?k=v");
    }
}

#[cfg(all(feature = "global", feature = "sync"))]
#[test]
fn global_sync_cell_supports_scoped_isolation_and_lifecycle() {
    use axutils_http::{GlobalError, HttpClient, HttpConfig, global_sync};
    use axutils_testkit::http::{HttpMockResponse, HttpMockServer};

    let s1 = HttpMockServer::start_handler(|_, _| HttpMockResponse::ok(b"one".to_vec()));
    let s2 = HttpMockServer::start_handler(|_, _| HttpMockResponse::ok(b"two".to_vec()));
    let c1 = HttpClient::new(
        HttpConfig::builder()
            .base_url(s1.url())
            .unwrap()
            .build()
            .unwrap(),
    )
    .unwrap();
    let c2 = HttpClient::new(
        HttpConfig::builder()
            .base_url(s2.url())
            .unwrap()
            .build()
            .unwrap(),
    )
    .unwrap();

    global_sync().with_scoped(c1.clone(), || {
        assert_eq!(
            global_sync().get().unwrap().get("/").send().unwrap().body(),
            b"one"
        );
        global_sync().with_scoped(c2.clone(), || {
            assert_eq!(
                global_sync().get().unwrap().get("/").send().unwrap().body(),
                b"two"
            );
        });
        assert_eq!(
            global_sync().get().unwrap().get("/").send().unwrap().body(),
            b"one"
        );
    });

    let _ = global_sync().take();
    assert!(matches!(
        global_sync().get(),
        Err(GlobalError::NotInitialized)
    ));
    global_sync().init(c1).unwrap();
    assert!(matches!(
        global_sync().init(c2.clone()),
        Err(GlobalError::AlreadyInitialized)
    ));
    assert!(global_sync().replace(c2).is_some());
    assert!(global_sync().take().is_some());
}

#[cfg(all(feature = "global", feature = "async"))]
#[tokio::test(flavor = "current_thread")]
async fn global_async_cell_supports_scoped_async_and_single_flight_init() {
    use axutils_http::{AsyncHttpClient, HttpConfig, global_async};
    use axutils_testkit::http::{HttpMockResponse, HttpMockServer};

    let s = HttpMockServer::start_handler(|_, _| HttpMockResponse::ok(b"async-global".to_vec()));
    let c = AsyncHttpClient::new(
        HttpConfig::builder()
            .base_url(s.url())
            .unwrap()
            .build()
            .unwrap(),
    )
    .unwrap();

    global_async()
        .with_scoped_async(c.clone(), async {
            let body = global_async()
                .get()
                .unwrap()
                .get("/ping")
                .send()
                .await
                .unwrap()
                .into_body();
            assert_eq!(body, b"async-global");
        })
        .await;

    let _ = global_async().take();
    let initialized = global_async()
        .get_or_try_init_async(|| async { Ok::<_, axutils_http::HttpError>(c.clone()) })
        .await
        .unwrap();
    assert_eq!(
        initialized.get("/ok").send().await.unwrap().body(),
        b"async-global"
    );
    let _ = global_async().take();
}

#[cfg(all(feature = "tracing", feature = "sync"))]
#[test]
fn tracing_emits_redacted_http_events_only() {
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
        thread::{self, ThreadId},
    };

    use axutils_http::{HttpClient, HttpConfig, HttpMethod, RetryPolicy};
    use axutils_testkit::http::{HttpMockResponse, HttpMockServer};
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

    struct Recorder<'a>(&'a mut BTreeMap<String, String>);
    impl Visit for Recorder<'_> {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().to_owned(), value.to_owned());
        }
        fn record_u64(&mut self, field: &Field, value: u64) {
            self.0.insert(field.name().to_owned(), value.to_string());
        }
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }
    }

    struct ThreadSub {
        owner: ThreadId,
        events: Arc<Mutex<Vec<CapturedEvent>>>,
    }
    impl Subscriber for ThreadSub {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.level() <= &Level::DEBUG
        }
        fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }
        fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
        fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
        fn event(&self, event: &Event<'_>) {
            if thread::current().id() != self.owner {
                return;
            }
            let mut fields = BTreeMap::new();
            event.record(&mut Recorder(&mut fields));
            self.events.lock().unwrap().push(CapturedEvent {
                target: event.metadata().target().to_owned(),
                level: *event.metadata().level(),
                fields,
            });
        }
        fn enter(&self, _: &span::Id) {}
        fn exit(&self, _: &span::Id) {}
    }

    let events = Arc::new(Mutex::new(Vec::new()));
    subscriber::set_global_default(ThreadSub {
        owner: thread::current().id(),
        events: Arc::clone(&events),
    })
    .expect("install HTTP test subscriber once");

    let server = HttpMockServer::start_sequence(vec![
        HttpMockResponse::status(503, b"retry".to_vec()),
        HttpMockResponse::ok(b"ok".to_vec()),
        HttpMockResponse::status(404, b"missing".to_vec()),
    ]);
    let client = HttpClient::new(
        HttpConfig::builder()
            .base_url(server.url())
            .unwrap()
            .retry_policy(
                RetryPolicy::new()
                    .with_backoff(Duration::from_millis(1), Duration::from_millis(2))
                    .unwrap(),
            )
            .build()
            .unwrap(),
    )
    .unwrap();

    let secret_path = "/SECRET_PATH_999";
    let secret_header = "SECRET_AUTH_TOKEN_XYZ";
    let custom_method = HttpMethod::custom("SECRET_VERB").unwrap();
    let _ = client
        .get(secret_path)
        .header("Authorization", secret_header)
        .send()
        .unwrap();
    let _ = client.request(custom_method, "/not-found").send().unwrap();
    let _ = client.get("http://@bad.example/SECRET_BAD").send();

    let captured = events.lock().unwrap();
    let rendered = format!("{captured:?}");
    assert!(!rendered.contains("SECRET_PATH_999"));
    assert!(!rendered.contains("SECRET_AUTH_TOKEN_XYZ"));
    assert!(!rendered.contains("SECRET_VERB"));
    assert!(!rendered.contains("SECRET_BAD"));

    assert!(captured.iter().any(|e| {
        e.target == "axutils::http"
            && e.fields.get("operation").map(String::as_str) == Some("request_retry")
    }));
    assert!(captured.iter().any(|e| {
        e.target == "axutils::http"
            && e.level == Level::DEBUG
            && e.fields.get("outcome").map(String::as_str) == Some("success")
    }));
    assert!(captured.iter().any(|e| {
        e.target == "axutils::http"
            && e.level == Level::WARN
            && e.fields.get("outcome").map(String::as_str) == Some("http_status")
            && e.fields.get("status").map(String::as_str) == Some("404")
    }));
    assert!(captured.iter().any(|e| {
        e.target == "axutils::http"
            && e.level == Level::WARN
            && e.fields.get("outcome").map(String::as_str) == Some("error")
            && e.fields.get("error_code").map(String::as_str) == Some("http_invalid_url")
    }));
}

#[test]
fn methods_options_and_headers_cover_full_domain_surface() {
    use std::str::FromStr;

    // 1. 覆盖全部 9 种标准方法与自定义 MethodToken 的解析、展示与幂等安全标记。
    let standard = [
        ("GET", HttpMethod::Get, true),
        ("HEAD", HttpMethod::Head, true),
        ("POST", HttpMethod::Post, false),
        ("PUT", HttpMethod::Put, false),
        ("PATCH", HttpMethod::Patch, false),
        ("DELETE", HttpMethod::Delete, false),
        ("OPTIONS", HttpMethod::Options, true),
        ("TRACE", HttpMethod::Trace, false),
        ("CONNECT", HttpMethod::Connect, false),
    ];
    for (name, expected, safe) in standard {
        let parsed = HttpMethod::from_str(name).unwrap();
        assert_eq!(parsed, expected);
        assert_eq!(parsed.as_str(), name);
        assert_eq!(parsed.to_string(), name);
        assert_eq!(parsed.is_idempotent_safe(), safe);
    }
    let token = MethodToken::new("PURGE").unwrap();
    assert_eq!(token.as_ref(), "PURGE");
    assert_eq!(token.to_string(), "PURGE");
    let custom = HttpMethod::from_str("PURGE").unwrap();
    assert_eq!(custom, HttpMethod::Custom(token));
    assert_eq!(custom.as_str(), "PURGE");
    assert_eq!(custom.to_string(), "PURGE");
    assert!(!custom.is_idempotent_safe());
    assert!(MethodToken::new("").is_err());
    assert!(MethodToken::new("A".repeat(65)).is_err());

    // 2. HttpRequestOptions 全部建造方法、访问器、校验与 Debug 脱敏。
    let options = HttpRequestOptions::new()
        .with_header("Authorization", "Bearer OPT_SECRET_TOKEN")
        .unwrap()
        .append_header("X-Tag", "a")
        .unwrap()
        .append_header("X-Tag", "b")
        .unwrap()
        .with_timeout(Duration::from_secs(5))
        .unwrap()
        .with_max_attempts(4)
        .unwrap()
        .with_max_retries(2)
        .unwrap()
        .with_deduplication_policy(DeduplicationPolicy::in_flight(8).unwrap());
    assert_eq!(options.headers().len(), 3);
    assert_eq!(options.timeout(), Some(Duration::from_secs(5)));
    assert_eq!(options.retry_policy().unwrap().max_attempts(), 3);
    assert_eq!(options.retry_policy().unwrap().max_retries(), 2);
    assert!(options.deduplication_policy().is_some());
    assert!(!format!("{options:?}").contains("OPT_SECRET_TOKEN"));
    assert_eq!(
        HttpRequestOptions::new()
            .with_timeout(Duration::ZERO)
            .unwrap_err(),
        HttpError::InvalidRequest { field: "timeout" }
    );
    assert_eq!(
        HttpRequestOptions::new()
            .with_timeout(Duration::from_secs(3601))
            .unwrap_err(),
        HttpError::InvalidRequest { field: "timeout" }
    );
    assert_eq!(
        HttpRequestOptions::new().with_max_attempts(0).unwrap_err(),
        HttpError::InvalidConfig {
            field: "max_attempts",
        }
    );
    assert_eq!(
        HttpRequestOptions::new().with_max_retries(16).unwrap_err(),
        HttpError::InvalidConfig {
            field: "max_retries",
        }
    );
    let with_policy = HttpRequestOptions::new().with_retry_policy(RetryPolicy::disabled());
    assert_eq!(with_policy.retry_policy().unwrap().max_attempts(), 1);
}

#[cfg(any(feature = "sync", feature = "async"))]
#[test]
fn config_and_request_builders_validate_bounds_and_redact_debug() {
    use axutils_http::{HttpConfig, HttpRequest};
    use axutils_testkit::tls::FIXTURE_CA_PEM;

    // 1. HttpConfigBuilder 全量 setter/getter、边界报错与 Debug 脱敏。
    let mut defaults = HttpHeaders::new();
    defaults.set("X-Base", "SECRET_BASE_HDR").unwrap();
    let builder = HttpConfig::builder()
        .base_url("https://api.example.com/v1/")
        .unwrap()
        .default_headers(defaults)
        .with_default_header("X-Extra", "SECRET_EXTRA_HDR")
        .unwrap()
        .request_timeout(Duration::from_secs(12))
        .unwrap()
        .connect_timeout(Duration::from_secs(3))
        .unwrap()
        .max_request_body_bytes(4096)
        .unwrap()
        .max_response_body_bytes(8192)
        .unwrap()
        .max_idle_connections_per_host(16)
        .unwrap()
        .idle_connection_timeout(Duration::from_secs(45))
        .unwrap()
        .max_redirects(3)
        .unwrap()
        .with_root_ca_pem(FIXTURE_CA_PEM)
        .unwrap()
        .retry_policy(RetryPolicy::disabled())
        .deduplication_policy(DeduplicationPolicy::in_flight(16).unwrap());
    let builder_dbg = format!("{builder:?}");
    assert!(!builder_dbg.contains("api.example.com"));
    assert!(!builder_dbg.contains("SECRET_BASE_HDR"));
    assert!(!builder_dbg.contains("BEGIN CERTIFICATE"));

    let config = builder.build().unwrap();
    assert_eq!(config.base_url(), Some("https://api.example.com/v1/"));
    assert_eq!(config.default_headers().len(), 2);
    assert_eq!(config.request_timeout(), Duration::from_secs(12));
    assert_eq!(config.connect_timeout(), Duration::from_secs(3));
    assert_eq!(config.max_request_body_bytes(), 4096);
    assert_eq!(config.max_response_body_bytes(), 8192);
    assert_eq!(config.max_idle_connections_per_host(), 16);
    assert_eq!(config.idle_connection_timeout(), Duration::from_secs(45));
    assert_eq!(config.max_redirects(), 3);
    assert_eq!(config.custom_root_ca_count(), 1);
    assert_eq!(config.retry_policy().max_attempts(), 1);
    assert!(config.deduplication_policy().is_enabled());
    let config_dbg = format!("{config:?}");
    assert!(!config_dbg.contains("api.example.com"));
    assert!(!config_dbg.contains("SECRET_EXTRA_HDR"));

    // 非法配置逐项校验。
    assert_eq!(
        HttpConfig::builder()
            .base_url("ftp://example.com")
            .unwrap_err(),
        HttpError::InvalidUrl
    );
    assert_eq!(
        HttpConfig::builder()
            .base_url("https://user:pass@example.com")
            .unwrap_err(),
        HttpError::InvalidUrl
    );
    assert_eq!(
        HttpConfig::builder()
            .base_url("https://example.com/#frag")
            .unwrap_err(),
        HttpError::InvalidUrl
    );
    assert_eq!(
        HttpConfig::builder()
            .request_timeout(Duration::ZERO)
            .unwrap_err(),
        HttpError::InvalidConfig {
            field: "request_timeout",
        }
    );
    assert_eq!(
        HttpConfig::builder()
            .connect_timeout(Duration::from_secs(3601))
            .unwrap_err(),
        HttpError::InvalidConfig {
            field: "connect_timeout",
        }
    );
    assert_eq!(
        HttpConfig::builder()
            .request_timeout(Duration::from_secs(2))
            .unwrap()
            .connect_timeout(Duration::from_secs(5))
            .unwrap()
            .build()
            .unwrap_err(),
        HttpError::InvalidConfig {
            field: "connect_timeout",
        }
    );
    assert_eq!(
        HttpConfig::builder().max_request_body_bytes(0).unwrap_err(),
        HttpError::InvalidConfig {
            field: "max_request_body_bytes",
        }
    );
    assert_eq!(
        HttpConfig::builder()
            .max_response_body_bytes(17 * 1024 * 1024)
            .unwrap_err(),
        HttpError::InvalidConfig {
            field: "max_response_body_bytes",
        }
    );
    assert_eq!(
        HttpConfig::builder()
            .max_idle_connections_per_host(0)
            .unwrap_err(),
        HttpError::InvalidConfig {
            field: "max_idle_connections_per_host",
        }
    );
    assert_eq!(
        HttpConfig::builder()
            .max_idle_connections_per_host(65)
            .unwrap_err(),
        HttpError::InvalidConfig {
            field: "max_idle_connections_per_host",
        }
    );
    assert_eq!(
        HttpConfig::builder()
            .idle_connection_timeout(Duration::from_millis(500))
            .unwrap_err(),
        HttpError::InvalidConfig {
            field: "idle_connection_timeout",
        }
    );
    assert_eq!(
        HttpConfig::builder().max_redirects(11).unwrap_err(),
        HttpError::InvalidConfig {
            field: "max_redirects",
        }
    );
    assert_eq!(
        HttpConfig::builder().with_root_ca_pem(b"").unwrap_err(),
        HttpError::InvalidConfig { field: "root_ca" }
    );
    assert_eq!(
        HttpConfig::builder()
            .with_root_ca_pem([0xff, 0xfe])
            .unwrap_err(),
        HttpError::InvalidConfig { field: "root_ca" }
    );
    assert_eq!(
        HttpConfig::builder()
            .with_root_ca_pem(b"-----BEGIN CERTIFICATE-----\ntruncated")
            .unwrap_err(),
        HttpError::InvalidConfig { field: "root_ca" }
    );
    assert_eq!(
        HttpConfig::builder()
            .with_root_ca_pem(b"not a pem")
            .unwrap_err(),
        HttpError::InvalidConfig { field: "root_ca" }
    );
    let mut too_many_certs = Vec::new();
    for _ in 0..33 {
        too_many_certs
            .extend_from_slice(b"-----BEGIN CERTIFICATE-----\nAA==\n-----END CERTIFICATE-----\n");
    }
    assert_eq!(
        HttpConfig::builder()
            .with_root_ca_pem(too_many_certs)
            .unwrap_err(),
        HttpError::InvalidConfig { field: "root_ca" }
    );

    // 2. HttpRequest 与 HttpRequestBuilder 全量 API、错误校验与脱敏。
    let req = HttpRequest::new(HttpMethod::Post, "/relative/path")
        .unwrap()
        .with_header("X-Req", "SECRET_REQ_HDR")
        .unwrap()
        .append_header("X-List", "1")
        .unwrap()
        .append_header("X-List", "2")
        .unwrap()
        .with_body("SECRET_REQ_BODY")
        .unwrap()
        .with_timeout(Duration::from_secs(7))
        .unwrap()
        .with_retry_policy(RetryPolicy::disabled())
        .with_deduplication_policy(DeduplicationPolicy::disabled());
    assert_eq!(req.method(), &HttpMethod::Post);
    assert_eq!(req.url(), "/relative/path");
    assert_eq!(req.headers().len(), 3);
    assert_eq!(req.body(), Some(b"SECRET_REQ_BODY".as_slice()));
    assert_eq!(req.body_bytes().unwrap().as_ref(), b"SECRET_REQ_BODY");
    assert_eq!(req.timeout(), Some(Duration::from_secs(7)));
    assert_eq!(req.retry_policy().unwrap().max_attempts(), 1);
    assert!(!req.deduplication_policy().unwrap().is_enabled());
    let req_dbg = format!("{req:?}");
    assert!(!req_dbg.contains("/relative/path"));
    assert!(!req_dbg.contains("SECRET_REQ_HDR"));
    assert!(!req_dbg.contains("SECRET_REQ_BODY"));

    assert_eq!(
        HttpRequest::new(HttpMethod::Get, "//evil.example/a").unwrap_err(),
        HttpError::InvalidUrl
    );
    assert_eq!(
        HttpRequest::new(HttpMethod::Get, "/bad\\path").unwrap_err(),
        HttpError::InvalidUrl
    );
    assert_eq!(
        HttpRequest::new(HttpMethod::Get, "bad\nurl").unwrap_err(),
        HttpError::InvalidUrl
    );
    assert_eq!(
        HttpRequest::new(HttpMethod::Get, "https://example.com/")
            .unwrap()
            .with_timeout(Duration::ZERO)
            .unwrap_err(),
        HttpError::InvalidRequest { field: "timeout" }
    );

    assert_eq!(
        HttpRequest::builder().build().unwrap_err(),
        HttpError::InvalidRequest { field: "method" }
    );
    assert_eq!(
        HttpRequest::builder()
            .method(HttpMethod::Get)
            .build()
            .unwrap_err(),
        HttpError::InvalidRequest { field: "url" }
    );
    let rb = HttpRequest::builder()
        .method(HttpMethod::Put)
        .url("https://api.example.com/secret-res")
        .header("X-A", "SECRET_BUILDER_VAL")
        .unwrap()
        .append_header("X-B", "2")
        .unwrap()
        .body("SECRET_BUILDER_BODY")
        .unwrap()
        .timeout(Duration::from_secs(4))
        .unwrap()
        .retry_policy(RetryPolicy::disabled())
        .deduplication_policy(DeduplicationPolicy::disabled());
    let rb_dbg = format!("{rb:?}");
    assert!(!rb_dbg.contains("secret-res"));
    assert!(!rb_dbg.contains("SECRET_BUILDER_VAL"));
    assert!(!rb_dbg.contains("SECRET_BUILDER_BODY"));
    let built = rb.build().unwrap();
    assert_eq!(built.url(), "https://api.example.com/secret-res");
    assert_eq!(built.body(), Some(b"SECRET_BUILDER_BODY".as_slice()));
}

#[cfg(feature = "sync")]
#[test]
fn sync_builder_full_surface_response_accessors_and_edge_errors() {
    use axutils_http::{HttpClient, HttpConfig};
    use axutils_testkit::http::{HttpMockResponse, HttpMockServer};

    let server = HttpMockServer::start_handler(|req, _| match req.path.as_str() {
        "/non-utf8" => {
            HttpMockResponse::ok(vec![0xff, 0xfe, 0xfd]).with_header("X-Server", "SECRET_RESP_HDR")
        }
        _ => HttpMockResponse::ok(b"sync-surface-ok".to_vec())
            .with_header("X-Echo-Method", req.method.clone()),
    });
    let client = HttpClient::new(
        HttpConfig::builder()
            .base_url(server.url())
            .unwrap()
            .max_request_body_bytes(64)
            .unwrap()
            .build()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(client.config().max_request_body_bytes(), 64);
    assert!(!format!("{client:?}").contains(&server.url()));

    // 覆盖全部链式动词、options/headers/append_header/timeout/retry/dedup/build 与 HttpResponse 全部访问器。
    let mut extra = HttpHeaders::new();
    extra.append("X-Batch", "v1").unwrap();
    let options = HttpRequestOptions::new()
        .with_header("X-Opt", "1")
        .unwrap()
        .with_timeout(Duration::from_secs(2))
        .unwrap()
        .with_retry_policy(RetryPolicy::disabled())
        .with_deduplication_policy(DeduplicationPolicy::disabled());

    let built = client
        .put("/put-check")
        .append_header("X-Append", "a")
        .headers(extra.clone())
        .body("payload")
        .timeout(Duration::from_secs(2))
        .retry_policy(RetryPolicy::disabled())
        .deduplication_policy(DeduplicationPolicy::disabled())
        .options(options.clone())
        .build()
        .unwrap();
    assert_eq!(built.method(), &HttpMethod::Put);

    let put_resp = client
        .put("/put")
        .body("p")
        .options(options)
        .send()
        .unwrap();
    assert!(put_resp.is_success());
    assert_eq!(put_resp.header("x-echo-method"), Some(b"PUT".as_slice()));
    assert!(!put_resp.headers().is_empty());
    assert_eq!(put_resp.bytes().as_ref(), b"sync-surface-ok");
    assert_eq!(put_resp.clone().into_bytes().as_ref(), b"sync-surface-ok");
    assert_eq!(put_resp.clone().into_body(), b"sync-surface-ok".to_vec());
    assert!(!format!("{put_resp:?}").contains("sync-surface-ok"));

    for resp in [
        client.patch("/patch").headers(extra).send().unwrap(),
        client.delete("/delete").send().unwrap(),
        client.head("/head").send().unwrap(),
    ] {
        assert!(resp.is_success());
    }

    // 非法 UTF-8 响应体与请求体超限校验。
    let bin = client.get("/non-utf8").send().unwrap();
    assert_eq!(bin.text().unwrap_err(), HttpError::InvalidUtf8);
    assert!(!format!("{bin:?}").contains("SECRET_RESP_HDR"));
    assert_eq!(
        client
            .post("/big")
            .body(vec![b'x'; 128])
            .send()
            .unwrap_err(),
        HttpError::RequestBodyTooLarge { limit: 64 }
    );

    // 无 base_url 时发相对路径报错。
    let no_base = HttpClient::new(HttpConfig::default()).unwrap();
    assert_eq!(
        no_base.get("/relative").send().unwrap_err(),
        HttpError::InvalidUrl
    );

    // 链式错误短路：首个错误保留。
    assert_eq!(
        client
            .get("/ok")
            .timeout(Duration::ZERO)
            .header("X-Bad\r\n", "v")
            .build()
            .unwrap_err(),
        HttpError::InvalidRequest { field: "timeout" }
    );

    #[cfg(feature = "json")]
    {
        use serde::Serialize;

        #[derive(Serialize)]
        struct BadSeq {
            items: Vec<u32>,
        }
        #[derive(Serialize)]
        struct Pair {
            a: &'static str,
        }

        // 绝对 URL 追加 query + 相对路径已有 ?/& 追加 query + 不可序列化 query/form/json 错误分支。
        let abs_req = client
            .get(format!("{}/abs?existing=1", server.url()))
            .query(&Pair { a: "2" })
            .build()
            .unwrap();
        assert_eq!(
            abs_req.url(),
            format!("{}/abs?existing=1&a=2", server.url())
        );

        let rel_req = client
            .get("/rel?x=1")
            .query(&Pair { a: "2" })
            .build()
            .unwrap();
        assert_eq!(rel_req.url(), "/rel?x=1&a=2");

        let rel_amp = client
            .get("/rel?x=1&")
            .query(&Pair { a: "3" })
            .build()
            .unwrap();
        assert_eq!(rel_amp.url(), "/rel?x=1&a=3");

        assert_eq!(
            client
                .get("/bad-query")
                .query(&BadSeq { items: vec![1, 2] })
                .build()
                .unwrap_err(),
            HttpError::QuerySerialize
        );
        assert_eq!(
            client
                .post("/bad-form")
                .form(&BadSeq { items: vec![1, 2] })
                .build()
                .unwrap_err(),
            HttpError::FormSerialize
        );

        // 自定义 content-type 不会被 json/form 覆盖。
        let custom_ct = client
            .post("/ct")
            .header("Content-Type", "application/vnd.custom+json")
            .json(&Pair { a: "v" })
            .build()
            .unwrap();
        assert_eq!(
            custom_ct.headers().get("content-type"),
            Some(b"application/vnd.custom+json".as_slice())
        );
    }
}

#[cfg(feature = "async")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_builder_full_surface_completed_cache_and_redirect_errors() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axutils_http::{AsyncHttpClient, HttpConfig};
    use axutils_testkit::http::{HttpMockResponse, HttpMockServer};

    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let hits_clone = std::sync::Arc::clone(&hits);
    let server = HttpMockServer::start_handler(move |req, _| match req.path.as_str() {
        "/cached" => {
            let n = hits_clone.fetch_add(1, Ordering::AcqRel) + 1;
            HttpMockResponse::ok(format!("hit-{n}").into_bytes())
        }
        "/loop" => HttpMockResponse::status(302, b"loop".to_vec()).with_header("Location", "/loop"),
        "/big-resp" => HttpMockResponse::ok(vec![b'z'; 512]),
        _ => HttpMockResponse::ok(b"async-surface-ok".to_vec())
            .with_header("X-Echo-Method", req.method.clone()),
    });

    let client = AsyncHttpClient::new(
        HttpConfig::builder()
            .base_url(server.url())
            .unwrap()
            .max_response_body_bytes(128)
            .unwrap()
            .max_redirects(2)
            .unwrap()
            .retry_policy(RetryPolicy::disabled())
            .deduplication_policy(
                DeduplicationPolicy::with_completed_ttl(Duration::from_secs(5), 16, 16, 65_536)
                    .unwrap(),
            )
            .build()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(client.config().max_response_body_bytes(), 128);
    assert!(!format!("{client:?}").contains(&server.url()));

    // 1. 异步完成缓存命中 + 零拷贝克隆。
    let r1 = client.get("/cached").send().await.unwrap();
    let r2 = client.get("/cached").send().await.unwrap();
    assert_eq!(r1.body(), b"hit-1");
    assert_eq!(r2.body(), b"hit-1");
    assert_eq!(hits.load(Ordering::Acquire), 1);

    // 2. 覆盖全部 AsyncRequestBuilder 便捷方法。
    let mut extra = HttpHeaders::new();
    extra.append("X-Async-Batch", "1").unwrap();
    let opts = HttpRequestOptions::new()
        .with_header("X-Opt", "async")
        .unwrap()
        .with_timeout(Duration::from_secs(2))
        .unwrap();

    let draft_built = client
        .request(HttpMethod::Put, "/put")
        .header("X-A", "1")
        .append_header("X-B", "2")
        .headers(extra)
        .body("async-body")
        .timeout(Duration::from_secs(2))
        .retry_policy(RetryPolicy::disabled())
        .deduplication_policy(DeduplicationPolicy::disabled())
        .options(opts.clone())
        .build()
        .unwrap();
    assert_eq!(draft_built.method(), &HttpMethod::Put);

    for resp in [
        client.post("/post").body("p").send().await.unwrap(),
        client.put("/put").options(opts).send().await.unwrap(),
        client.delete("/del").send().await.unwrap(),
        client.head("/head").send().await.unwrap(),
    ] {
        assert!(resp.is_success());
    }

    #[cfg(feature = "json")]
    {
        use serde::Serialize;

        #[derive(Serialize)]
        struct FormBody {
            k: &'static str,
        }
        let form_resp = client
            .post("/form")
            .form(&FormBody { k: "v" })
            .send()
            .await
            .unwrap();
        assert!(form_resp.is_success());
    }

    // 3. 响应体超限与重定向超限。
    assert_eq!(
        client
            .get("/big-resp")
            .deduplication_policy(DeduplicationPolicy::disabled())
            .send()
            .await
            .unwrap_err(),
        HttpError::ResponseTooLarge { limit: 128 }
    );
    assert_eq!(
        client
            .get("/loop")
            .deduplication_policy(DeduplicationPolicy::disabled())
            .send()
            .await
            .unwrap_err(),
        HttpError::TooManyRedirects { limit: 2 }
    );
}

#[test]
fn v410_http_status_error_meta_and_options_bearer_auth() {
    for (status, cat, retryable) in [
        (401, ErrorCategory::Auth, false),
        (403, ErrorCategory::Auth, false),
        (404, ErrorCategory::InvalidInput, false),
        (408, ErrorCategory::Timeout, true),
        (409, ErrorCategory::Conflict, false),
        (429, ErrorCategory::RateLimited, true),
        (503, ErrorCategory::Unavailable, true),
        (400, ErrorCategory::InvalidInput, false),
    ] {
        let err = HttpError::HttpStatus { status };
        assert_eq!(err.category(), cat);
        assert_eq!(err.error_code(), "http_status_error");
        assert_eq!(err.is_retryable(), retryable);
        assert!(err.source().is_none());
    }

    let opts = HttpRequestOptions::new()
        .with_bearer_auth("tok_123")
        .unwrap();
    assert_eq!(
        opts.headers().get("authorization"),
        Some(&b"Bearer tok_123"[..])
    );
    assert_eq!(
        HttpRequestOptions::new().with_bearer_auth(""),
        Err(HttpError::InvalidHeaderValue)
    );
    assert_eq!(
        HttpRequestOptions::new().with_bearer_auth("bad token"),
        Err(HttpError::InvalidHeaderValue)
    );
    assert_eq!(
        HttpRequestOptions::new().with_bearer_auth("bad\r\ntoken"),
        Err(HttpError::InvalidHeaderValue)
    );
    assert_eq!(
        HttpRequestOptions::new().with_bearer_auth("bad\u{00A0}token"),
        Err(HttpError::InvalidHeaderValue)
    );
    assert_eq!(
        HttpRequestOptions::new().with_bearer_auth("令牌"),
        Err(HttpError::InvalidHeaderValue)
    );
}

#[cfg(feature = "sync")]
#[test]
fn v410_sync_response_helpers_bearer_auth_and_send_json() {
    use axutils_http::{HttpClient, HttpConfig, HttpMethod, HttpRequest, RetryPolicy};
    use axutils_testkit::http::{HttpMockResponse, HttpMockServer};

    let server = HttpMockServer::start_handler(|req, _| match req.path.as_str() {
        "/redir" => HttpMockResponse::status(302, b"moved".to_vec()),
        "/notfound" => HttpMockResponse::status(404, b"missing".to_vec()),
        "/boom" => HttpMockResponse::status(503, b"down".to_vec()),
        "/ok" => {
            HttpMockResponse::json(200, br#"{"ok":true}"#.to_vec()).with_header("X-Msg", "hello")
        }
        _ => HttpMockResponse::status(400, b"bad".to_vec()),
    });
    let client = HttpClient::new(
        HttpConfig::builder()
            .base_url(server.url())
            .unwrap()
            .retry_policy(RetryPolicy::disabled())
            .build()
            .unwrap(),
    )
    .unwrap();

    let redir = client.get("/redir").send().unwrap();
    assert!(redir.is_redirection());
    assert!(!redir.is_client_error());
    assert_eq!(
        redir.error_for_status().unwrap_err(),
        HttpError::HttpStatus { status: 302 }
    );

    let nf = client.get("/notfound").send().unwrap();
    assert!(nf.is_client_error());
    assert_eq!(
        nf.error_for_status().unwrap_err(),
        HttpError::HttpStatus { status: 404 }
    );

    let boom = client.get("/boom").send().unwrap();
    assert!(boom.is_server_error());

    let ok = client.get("/ok").bearer_auth("my-jwt").send().unwrap();
    assert_eq!(ok.header_str("x-msg").unwrap(), Some("hello"));
    assert_eq!(ok.header_str("x-none").unwrap(), None);
    assert!(ok.error_for_status().is_ok());

    let last = server.requests().last().unwrap().clone();
    assert_eq!(last.header("authorization"), Some("Bearer my-jwt"));

    let built = HttpRequest::builder()
        .method(HttpMethod::Get)
        .url("/ok")
        .bearer_auth("builder-tok")
        .unwrap()
        .build()
        .unwrap();
    assert_eq!(
        built.headers().get("authorization"),
        Some(&b"Bearer builder-tok"[..])
    );

    #[cfg(feature = "json")]
    {
        #[derive(serde::Deserialize, Debug, PartialEq)]
        struct OkBody {
            ok: bool,
        }
        let parsed: OkBody = client.get("/ok").send_json().unwrap();
        assert_eq!(parsed, OkBody { ok: true });
        assert_eq!(
            client.get("/notfound").send_json::<OkBody>().unwrap_err(),
            HttpError::HttpStatus { status: 404 }
        );
    }
}

#[cfg(all(feature = "async", feature = "json"))]
#[tokio::test]
async fn v410_async_bearer_auth_and_send_json() {
    use axutils_http::{AsyncHttpClient, HttpConfig, RetryPolicy};
    use axutils_testkit::http::{HttpMockResponse, HttpMockServer};

    #[derive(serde::Deserialize, Debug, PartialEq)]
    struct Reply {
        v: u32,
    }

    let server = HttpMockServer::start_handler(|req, _| {
        if req.header("authorization") == Some("Bearer async-tok") {
            HttpMockResponse::json(200, br#"{"v":7}"#.to_vec())
        } else {
            HttpMockResponse::status(401, b"unauthorized".to_vec())
        }
    });
    let client = AsyncHttpClient::new(
        HttpConfig::builder()
            .base_url(server.url())
            .unwrap()
            .retry_policy(RetryPolicy::disabled())
            .build()
            .unwrap(),
    )
    .unwrap();

    let ok: Reply = client
        .get("/check")
        .bearer_auth("async-tok")
        .send_json()
        .await
        .unwrap();
    assert_eq!(ok, Reply { v: 7 });
    assert_eq!(
        client.get("/check").send_json::<Reply>().await.unwrap_err(),
        HttpError::HttpStatus { status: 401 }
    );
}
