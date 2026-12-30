//! `axutils-axum` 统一端到端集成测试套件。
//!
//! 覆盖路由组装与立即报错、单次运行状态机、`drain_timeout` 慢连接强制退出、
//! `AxumConfig` 真实限额挂载（413 / 408 / 504 / 503）、RequestId、CORS、`catch-panic`、
//! Governor 限流、`global_server()` 作用域隔离、全链路脱敏与 `tracing` 观测。

use std::{
    error::Error,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    extract::{Request, State},
    middleware,
    routing::get,
};
use axutils_axum::{AxumApp, AxumConfig, AxumError, AxumServer, ShutdownReason};
use axutils_core::error::{ErrorCategory, ErrorMeta};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Notify, oneshot},
    task, time,
};

fn health_server() -> AxumServer {
    AxumApp::new()
        .route("/health", get(|| async { "ok" }))
        .into_server_builder()
        .expect("build builder")
        .build()
        .expect("build server")
}

async fn http_request(addr: SocketAddr, path: &str, headers: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let request =
        format!("GET {path} HTTP/1.1\r\nhost: localhost\r\n{headers}connection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("read");
    String::from_utf8(response).expect("utf8")
}

#[cfg(feature = "tower-http")]
async fn raw_http(addr: SocketAddr, request: &[u8]) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request).await.expect("write");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("read");
    String::from_utf8(response).expect("utf8")
}

#[test]
fn app_factories_state_and_matched_layer_fail_immediately() {
    let router: Router<String> = AxumApp::<String>::create_router();
    assert!(!router.has_routes());
    let server = AxumApp::from_router(router)
        .route(
            "/name",
            get(|State(name): State<String>| async move { name }),
        )
        .with_state("axutils".to_owned())
        .expect("with_state")
        .build()
        .expect("build");
    assert_eq!(server.config().drain_timeout(), Duration::from_secs(30));

    // 空路由上挂载 matched_route_layer 必须在收敛阶段立即返回 Err，消除延迟报错。
    let err = AxumApp::new()
        .with_matched_route_layer(middleware::from_fn(
            |req: Request, next: middleware::Next| async move { next.run(req).await },
        ))
        .into_server_builder()
        .unwrap_err();
    assert_eq!(
        err,
        AxumError::InvalidConfig {
            field: "matched_route_layer"
        }
    );

    // 校验 drain_timeout 边界。
    assert_eq!(
        AxumConfig::new()
            .with_drain_timeout(Duration::ZERO)
            .unwrap_err(),
        AxumError::InvalidConfig {
            field: "drain_timeout"
        }
    );
    assert_eq!(
        AxumConfig::new()
            .with_drain_timeout(Duration::from_secs(601))
            .unwrap_err(),
        AxumError::InvalidConfig {
            field: "drain_timeout"
        }
    );

    // 覆盖 route_service / nest / merge / fallback / Default / Debug。
    let svc = tower::service_fn(|_: Request| async { Ok::<_, std::convert::Infallible>("svc") });
    let nested = Router::new().route("/ping", get(|| async { "pong" }));
    let merged = Router::new().route("/merged", get(|| async { "merged" }));
    let app = AxumApp::default()
        .route_service("/svc", svc)
        .nest("/api", nested)
        .merge(merged)
        .fallback(|| async { "fallback" });
    assert!(format!("{app:?}").contains("AxumApp"));
    let builder = app.into_server_builder().unwrap();
    assert!(format!("{builder:?}").contains("AxumServerBuilder"));
    let built = builder.build().unwrap();
    assert!(format!("{built:?}").contains("AxumServer"));
    let handle = built.shutdown_handle();
    assert!(format!("{handle:?}").contains("ShutdownHandle"));
    assert_eq!(ShutdownReason::CtrlC.to_string(), "ctrl-c");
    assert_eq!(ShutdownReason::Sigterm.to_string(), "sigterm");
}

#[test]
fn error_meta_and_full_redaction_contract() {
    let io_err = AxumError::from(io::Error::new(
        io::ErrorKind::AddrInUse,
        "127.0.0.1:8080 SECRET_HOST_DETAIL",
    ));
    assert_eq!(io_err.category(), ErrorCategory::Io);
    assert_eq!(io_err.error_code(), "axum_io_error");
    assert!(!io_err.is_retryable());
    assert!(io_err.source().is_none());
    assert!(!io_err.to_string().contains("SECRET_HOST_DETAIL"));
    assert!(!format!("{io_err:?}").contains("SECRET_HOST_DETAIL"));

    let cases = [
        (
            AxumError::InvalidConfig {
                field: "drain_timeout",
            },
            ErrorCategory::Config,
            "axum_invalid_config",
        ),
        (
            AxumError::AlreadyRunning,
            ErrorCategory::Conflict,
            "axum_already_running",
        ),
        (
            AxumError::AlreadyStopped,
            ErrorCategory::Conflict,
            "axum_already_stopped",
        ),
        (
            AxumError::Abandoned,
            ErrorCategory::Internal,
            "axum_abandoned",
        ),
        (
            AxumError::NotRunning,
            ErrorCategory::Conflict,
            "axum_not_running",
        ),
        (
            AxumError::RuntimeRequired,
            ErrorCategory::Config,
            "axum_runtime_required",
        ),
        (
            AxumError::Signal {
                kind: io::ErrorKind::PermissionDenied,
            },
            ErrorCategory::Internal,
            "axum_signal_error",
        ),
        (
            AxumError::BackgroundTask,
            ErrorCategory::Internal,
            "axum_background_task",
        ),
    ];

    for (err, category, code) in cases {
        assert_eq!(err.category(), category);
        assert_eq!(err.error_code(), code);
        assert!(!err.is_retryable());
        assert!(!err.is_timeout());
        assert!(err.source().is_none());
        assert!(!err.to_string().is_empty());
    }
}

#[tokio::test]
async fn loopback_serves_and_preserves_custom_shutdown_reason() {
    let server = health_server();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = oneshot::channel();
    let running = {
        let server = server.clone();
        tokio::spawn(async move {
            server
                .serve_with_shutdown(listener, async move {
                    let _ = rx.await;
                    ShutdownReason::Custom("test".into())
                })
                .await
        })
    };

    let response = http_request(addr, "/health", "").await;
    assert!(response.starts_with("HTTP/1.1 200"));
    assert!(response.ends_with("ok"));

    tx.send(()).unwrap();
    let outcome = running.await.unwrap().unwrap();
    assert_eq!(outcome.local_addr(), addr);
    assert_eq!(outcome.reason(), &ShutdownReason::Custom("test".into()));
    assert!(!outcome.drain_timed_out());
    assert_eq!(
        server.serve_addr(addr).await.unwrap_err(),
        AxumError::AlreadyStopped
    );
}

#[tokio::test]
async fn slow_connection_triggers_drain_timeout_forced_exit() {
    let entered = Arc::new(Notify::new());
    let server = AxumApp::new()
        .route(
            "/hang",
            get({
                let entered = Arc::clone(&entered);
                move || async move {
                    entered.notify_one();
                    std::future::pending::<&'static str>().await
                }
            }),
        )
        .into_server_builder()
        .unwrap()
        .config(
            AxumConfig::new()
                .with_drain_timeout(Duration::from_millis(80))
                .unwrap(),
        )
        .build()
        .unwrap();

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = server.shutdown_handle();

    let serving = tokio::spawn(async move {
        server
            .serve_with_shutdown(listener, std::future::pending())
            .await
    });

    // 建立一个永不完成的慢请求连接，阻塞正常 graceful drain。
    let mut slow_stream = TcpStream::connect(addr).await.unwrap();
    slow_stream
        .write_all(b"GET /hang HTTP/1.1\r\nhost: localhost\r\n\r\n")
        .await
        .unwrap();
    entered.notified().await;

    // 触发关闭后必须在 drain_timeout 附近强制退出，而不是无限卡死。
    assert_eq!(
        handle.shutdown(ShutdownReason::Programmatic).unwrap(),
        ShutdownReason::Programmatic
    );
    let outcome = time::timeout(Duration::from_secs(2), serving)
        .await
        .expect("server must exit after drain_timeout instead of hanging")
        .unwrap()
        .unwrap();
    assert_eq!(outcome.reason(), &ShutdownReason::Programmatic);
    assert!(outcome.drain_timed_out());
    drop(slow_stream);
}

#[tokio::test]
async fn bind_failure_rolls_back_and_concurrent_or_abandoned_transitions_are_guarded() {
    let server = health_server();
    assert_eq!(
        server
            .shutdown_handle()
            .shutdown(ShutdownReason::Programmatic)
            .unwrap_err(),
        AxumError::NotRunning
    );

    // 占用端口触发 bind 失败后，状态应回滚为 Ready。
    let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let occupied_addr = occupied.local_addr().unwrap();
    assert!(matches!(
        server.serve_addr(occupied_addr).await,
        Err(AxumError::Io { .. })
    ));
    drop(occupied);

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let outcome = server
        .serve_with_shutdown(listener, async { ShutdownReason::Programmatic })
        .await
        .unwrap();
    assert_eq!(outcome.reason(), &ShutdownReason::Programmatic);

    // 并发启动拒绝与 abort 标记 Abandoned。
    let server2 = health_server();
    let listener2 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let running = {
        let server2 = server2.clone();
        tokio::spawn(async move {
            server2
                .serve_with_shutdown(listener2, std::future::pending())
                .await
        })
    };
    task::yield_now().await;
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    assert_eq!(
        server2.serve(other).await.unwrap_err(),
        AxumError::AlreadyRunning
    );
    running.abort();
    let _ = running.await;
    task::yield_now().await;
    assert_eq!(
        server2
            .serve_addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .await
            .unwrap_err(),
        AxumError::Abandoned
    );

    // shutdown future panic 返回 BackgroundTask 并标记 Abandoned。
    let server3 = health_server();
    let listener3 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let res = time::timeout(
        Duration::from_secs(1),
        server3.serve_with_shutdown(listener3, async {
            panic!("test shutdown panic");
        }),
    )
    .await
    .unwrap();
    assert_eq!(res.unwrap_err(), AxumError::BackgroundTask);
    assert_eq!(
        server3
            .shutdown_handle()
            .shutdown(ShutdownReason::Programmatic)
            .unwrap_err(),
        AxumError::Abandoned
    );
}

#[tokio::test]
async fn deferred_layers_preserve_declaration_order_and_matched_scope() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let make_layer = |name: &'static str, events: Arc<Mutex<Vec<&'static str>>>| {
        middleware::from_fn(move |request: Request, next: middleware::Next| {
            let events = Arc::clone(&events);
            async move {
                events.lock().unwrap().push(name);
                let response = next.run(request).await;
                events.lock().unwrap().push(match name {
                    "a" => "A",
                    "b" => "B",
                    _ => "M",
                });
                response
            }
        })
    };

    let server = AxumApp::new()
        .route("/ok", get(|| async { "ok" }))
        .with_layer(make_layer("a", Arc::clone(&events)))
        .with_layer(make_layer("b", Arc::clone(&events)))
        .with_matched_route_layer(make_layer("m", Arc::clone(&events)))
        .into_server_builder()
        .unwrap()
        .build()
        .unwrap();

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = oneshot::channel();
    let serving = tokio::spawn(async move {
        server
            .serve_with_shutdown(listener, async move {
                let _ = rx.await;
                ShutdownReason::Programmatic
            })
            .await
    });

    assert!(
        http_request(addr, "/ok", "")
            .await
            .starts_with("HTTP/1.1 200")
    );
    assert_eq!(&*events.lock().unwrap(), &["a", "b", "m", "M", "B", "A"]);

    events.lock().unwrap().clear();
    assert!(
        http_request(addr, "/missing", "")
            .await
            .starts_with("HTTP/1.1 404")
    );
    assert_eq!(&*events.lock().unwrap(), &["a", "b", "B", "A"]);

    tx.send(()).unwrap();
    serving.await.unwrap().unwrap();
}

#[cfg(feature = "tower")]
mod tower_tests {
    use super::*;

    #[tokio::test]
    async fn config_max_concurrency_fails_fast_with_503_end_to_end() {
        struct Gate {
            entered: Notify,
            release: Notify,
        }
        async fn held(State(gate): State<Arc<Gate>>) -> &'static str {
            gate.entered.notify_one();
            gate.release.notified().await;
            "ok"
        }

        assert_eq!(
            AxumConfig::new().with_max_concurrency(0).unwrap_err(),
            AxumError::InvalidConfig {
                field: "max_concurrency"
            }
        );

        let gate = Arc::new(Gate {
            entered: Notify::new(),
            release: Notify::new(),
        });
        assert!(
            AxumApp::new()
                .into_server_builder()
                .unwrap()
                .with_concurrency_limit(0)
                .is_err()
        );
        let _ = AxumApp::new()
            .into_server_builder()
            .unwrap()
            .with_concurrency_limit(4)
            .unwrap()
            .build()
            .unwrap();
        let server = AxumApp::from_router(Router::new().route("/held", get(held)))
            .with_state(Arc::clone(&gate))
            .unwrap()
            .config(AxumConfig::new().with_max_concurrency(1).unwrap())
            .build()
            .unwrap();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel();
        let serving = tokio::spawn(async move {
            server
                .serve_with_shutdown(listener, async move {
                    let _ = rx.await;
                    ShutdownReason::Programmatic
                })
                .await
        });

        let first = tokio::spawn(http_request(addr, "/held", ""));
        gate.entered.notified().await;
        let second = time::timeout(Duration::from_millis(300), http_request(addr, "/held", ""))
            .await
            .expect("must fail fast");
        assert!(second.starts_with("HTTP/1.1 503"));

        gate.release.notify_one();
        assert!(first.await.unwrap().starts_with("HTTP/1.1 200"));
        tx.send(()).unwrap();
        serving.await.unwrap().unwrap();
    }
}

#[cfg(feature = "tower-http")]
mod tower_http_tests {
    use axum::{
        http::{HeaderMap, HeaderName, HeaderValue, Method},
        routing::post,
    };
    use axutils_axum::{AxumCorsConfig, CorsOrigin, TimeoutStatus};

    use super::*;

    #[test]
    fn cors_config_private_fields_enforce_validation_on_setters() {
        assert!(
            AxumCorsConfig::new()
                .with_origins(CorsOrigin::Any)
                .unwrap()
                .with_allow_credentials(true)
                .is_err()
        );
        assert!(
            AxumCorsConfig::new()
                .with_allow_credentials(true)
                .unwrap()
                .with_origins(CorsOrigin::Any)
                .is_err()
        );
        assert!(
            AxumCorsConfig::new()
                .with_origins(CorsOrigin::List(vec![HeaderValue::from_static("*")]))
                .is_err()
        );
        assert!(
            AxumCorsConfig::new()
                .with_methods(vec![Method::from_bytes(b"*").unwrap()])
                .is_err()
        );
        assert!(
            AxumCorsConfig::new()
                .with_headers(vec![HeaderName::from_bytes(b"*").unwrap()])
                .is_err()
        );
        assert!(
            AxumCorsConfig::new()
                .with_expose_headers(vec![HeaderName::from_bytes(b"*").unwrap()])
                .is_err()
        );
        assert!(
            AxumCorsConfig::new()
                .with_max_age(Duration::from_secs(86_401))
                .is_err()
        );
        assert!(AxumConfig::new().with_max_body_bytes(0).is_err());
        assert!(
            AxumConfig::new()
                .with_service_timeout(Duration::ZERO)
                .is_err()
        );

        // 覆盖 CorsConfig 全部 getter、Disabled/Any/List 空列表以及显式 with_body_limit / with_timeout 校验。
        let cors = AxumCorsConfig::new()
            .with_origins(CorsOrigin::Any)
            .unwrap()
            .with_methods(vec![Method::GET])
            .unwrap()
            .with_headers(vec![HeaderName::from_static("x-custom")])
            .unwrap()
            .with_expose_headers(vec![HeaderName::from_static("x-expose")])
            .unwrap()
            .with_max_age(Duration::from_secs(120))
            .unwrap();
        assert_eq!(cors.origins(), &CorsOrigin::Any);
        assert_eq!(cors.methods(), &[Method::GET]);
        assert_eq!(cors.headers(), &[HeaderName::from_static("x-custom")]);
        assert_eq!(
            cors.expose_headers(),
            &[HeaderName::from_static("x-expose")]
        );
        assert!(!cors.allow_credentials());
        assert_eq!(cors.max_age(), Some(Duration::from_secs(120)));

        let _ = AxumApp::new()
            .into_server_builder()
            .unwrap()
            .with_cors(AxumCorsConfig::new())
            .with_cors(
                AxumCorsConfig::new()
                    .with_origins(CorsOrigin::List(Vec::new()))
                    .unwrap(),
            )
            .with_cors(cors)
            .with_body_limit(1024)
            .unwrap()
            .build()
            .unwrap();
        assert!(
            AxumApp::new()
                .into_server_builder()
                .unwrap()
                .with_body_limit(0)
                .is_err()
        );
        assert!(
            AxumApp::new()
                .into_server_builder()
                .unwrap()
                .with_timeout(Duration::ZERO, TimeoutStatus::RequestTimeout)
                .is_err()
        );
    }

    #[tokio::test]
    async fn config_body_limit_and_timeout_413_408_504_work_end_to_end() {
        // 413：仅通过 AxumConfig::with_max_body_bytes(4) 真实挂载生效。
        let body_server = AxumApp::new()
            .route("/body", post(|body: String| async move { body }))
            .into_server_builder()
            .unwrap()
            .config(AxumConfig::new().with_max_body_bytes(4).unwrap())
            .build()
            .unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            body_server
                .serve_with_shutdown(listener, async move {
                    let _ = rx.await;
                    ShutdownReason::Programmatic
                })
                .await
        });

        let known = raw_http(
            addr,
            b"POST /body HTTP/1.1\r\nhost: localhost\r\ncontent-length: 5\r\nconnection: close\r\n\r\n12345",
        )
        .await;
        assert!(known.starts_with("HTTP/1.1 413"));

        let chunked = raw_http(
            addr,
            b"POST /body HTTP/1.1\r\nhost: localhost\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n3\r\n123\r\n2\r\n45\r\n0\r\n\r\n",
        )
        .await;
        assert!(chunked.starts_with("HTTP/1.1 413"));

        let ok = raw_http(
            addr,
            b"POST /body HTTP/1.1\r\nhost: localhost\r\ncontent-length: 4\r\nconnection: close\r\n\r\n1234",
        )
        .await;
        assert!(ok.starts_with("HTTP/1.1 200"));
        tx.send(()).unwrap();
        task.await.unwrap().unwrap();

        // 504：通过 AxumConfig::with_service_timeout + GatewayTimeout 真实挂载生效。
        let gw_server = AxumApp::new()
            .route("/slow", get(std::future::pending::<&'static str>))
            .into_server_builder()
            .unwrap()
            .config(
                AxumConfig::new()
                    .with_service_timeout(Duration::from_millis(15))
                    .unwrap()
                    .with_timeout_status(TimeoutStatus::GatewayTimeout),
            )
            .with_request_id()
            .build()
            .unwrap();
        let gw_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let gw_addr = gw_listener.local_addr().unwrap();
        let (gw_tx, gw_rx) = oneshot::channel();
        let gw_task = tokio::spawn(async move {
            gw_server
                .serve_with_shutdown(gw_listener, async move {
                    let _ = gw_rx.await;
                    ShutdownReason::Programmatic
                })
                .await
        });
        let gw_resp = http_request(gw_addr, "/slow", "").await;
        assert!(gw_resp.starts_with("HTTP/1.1 504"));
        assert!(gw_resp.to_ascii_lowercase().contains("x-request-id:"));
        gw_tx.send(()).unwrap();
        gw_task.await.unwrap().unwrap();

        // 408：显式 with_timeout(RequestTimeout) 生效。
        let t_server = AxumApp::new()
            .route("/slow", get(std::future::pending::<&'static str>))
            .into_server_builder()
            .unwrap()
            .with_timeout(Duration::from_millis(15), TimeoutStatus::RequestTimeout)
            .unwrap()
            .build()
            .unwrap();
        let t_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let t_addr = t_listener.local_addr().unwrap();
        let (t_tx, t_rx) = oneshot::channel();
        let t_task = tokio::spawn(async move {
            t_server
                .serve_with_shutdown(t_listener, async move {
                    let _ = t_rx.await;
                    ShutdownReason::Programmatic
                })
                .await
        });
        let t_resp = http_request(t_addr, "/slow", "").await;
        assert!(t_resp.starts_with("HTTP/1.1 408"));
        t_tx.send(()).unwrap();
        t_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn request_id_cors_and_catch_panic_work_end_to_end() {
        async fn id_handler(headers: HeaderMap) -> (HeaderMap, String) {
            let seen = headers
                .get("x-request-id")
                .expect("internal id")
                .to_str()
                .unwrap()
                .to_owned();
            let mut resp = HeaderMap::new();
            resp.insert("x-request-id", HeaderValue::from_static("handler-conflict"));
            (resp, seen)
        }
        async fn panic_handler() -> &'static str {
            panic!("TOP_SECRET_PANIC_PAYLOAD")
        }

        let cors = AxumCorsConfig::new()
            .with_origins(CorsOrigin::List(vec![HeaderValue::from_static(
                "https://example.test",
            )]))
            .unwrap()
            .with_methods(vec![Method::GET])
            .unwrap()
            .with_max_age(Duration::from_secs(60))
            .unwrap();

        let server = AxumApp::new()
            .route("/id", get(id_handler))
            .route("/panic", get(panic_handler))
            .into_server_builder()
            .unwrap()
            .with_cors(cors)
            .with_request_id()
            .with_catch_panic()
            .build()
            .unwrap();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            server
                .serve_with_shutdown(listener, async move {
                    let _ = rx.await;
                    ShutdownReason::Programmatic
                })
                .await
        });

        // RequestId 防伪造与覆盖。
        let id_resp = http_request(
            addr,
            "/id",
            "x-request-id: spoofed\r\norigin: https://example.test\r\n",
        )
        .await;
        let (headers, body) = id_resp.split_once("\r\n\r\n").unwrap();
        let header_id = headers
            .lines()
            .find_map(|line| line.strip_prefix("x-request-id: "))
            .expect("response id");
        assert_ne!(header_id, "spoofed");
        assert_ne!(header_id, "handler-conflict");
        assert_eq!(body, header_id);
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("access-control-allow-origin: https://example.test")
        );

        // OPTIONS 预检。
        let preflight = raw_http(
            addr,
            b"OPTIONS /id HTTP/1.1\r\nhost: localhost\r\norigin: https://example.test\r\naccess-control-request-method: GET\r\nconnection: close\r\n\r\n",
        )
        .await
        .to_ascii_lowercase();
        assert!(preflight.starts_with("http/1.1 200"));
        assert!(preflight.contains("access-control-allow-methods: get"));

        // Catch-panic 脱敏 500 且保留 x-request-id。
        let panic_resp = http_request(addr, "/panic", "").await;
        assert!(panic_resp.starts_with("HTTP/1.1 500"));
        assert!(panic_resp.to_ascii_lowercase().contains("x-request-id:"));
        assert!(panic_resp.ends_with("Service panicked"));
        assert!(!panic_resp.contains("TOP_SECRET_PANIC_PAYLOAD"));

        tx.send(()).unwrap();
        task.await.unwrap().unwrap();
    }
}

#[cfg(feature = "governor")]
mod governor_tests {
    use std::num::NonZeroU32;

    use super::*;

    #[tokio::test]
    async fn governor_peer_and_forwarded_headers_rate_limit_end_to_end() {
        assert!(
            AxumApp::new()
                .into_server_builder()
                .unwrap()
                .with_governor_peer(Duration::from_secs(1), NonZeroU32::new(65_537).unwrap())
                .is_err()
        );
        assert!(
            AxumApp::new()
                .into_server_builder()
                .unwrap()
                .with_governor_peer(Duration::ZERO, NonZeroU32::MIN)
                .is_err()
        );

        let peer_server = AxumApp::new()
            .route("/", get(|| async { "ok" }))
            .into_server_builder()
            .unwrap()
            .with_governor_peer(Duration::from_secs(60), NonZeroU32::MIN)
            .unwrap()
            .build()
            .unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel();
        let serving = tokio::spawn(async move {
            peer_server
                .serve_with_shutdown(listener, async move {
                    let _ = rx.await;
                    ShutdownReason::Programmatic
                })
                .await
        });

        assert!(
            http_request(addr, "/", "")
                .await
                .starts_with("HTTP/1.1 200")
        );
        let limited = http_request(addr, "/", "").await;
        assert!(limited.starts_with("HTTP/1.1 429"));
        assert!(limited.to_ascii_lowercase().contains("retry-after:"));
        assert!(limited.ends_with("rate limit exceeded"));
        tx.send(()).unwrap();
        serving.await.unwrap().unwrap();

        let fwd_server = AxumApp::new()
            .route("/g", get(|| async { "ok" }))
            .into_server_builder()
            .unwrap()
            .with_governor_forwarded_headers_unchecked(Duration::from_secs(3600), NonZeroU32::MIN)
            .unwrap()
            .build()
            .unwrap();
        let fwd_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let fwd_addr = fwd_listener.local_addr().unwrap();
        let (fwd_tx, fwd_rx) = oneshot::channel();
        let fwd_task = tokio::spawn(async move {
            fwd_server
                .serve_with_shutdown(fwd_listener, async move {
                    let _ = fwd_rx.await;
                    ShutdownReason::Programmatic
                })
                .await
        });

        assert!(
            http_request(fwd_addr, "/g", "x-forwarded-for: 192.0.2.1\r\n")
                .await
                .starts_with("HTTP/1.1 200")
        );
        assert!(
            http_request(fwd_addr, "/g", "x-forwarded-for: 192.0.2.2\r\n")
                .await
                .starts_with("HTTP/1.1 200")
        );
        assert!(
            http_request(fwd_addr, "/g", "x-forwarded-for: 192.0.2.1\r\n")
                .await
                .starts_with("HTTP/1.1 429")
        );
        fwd_tx.send(()).unwrap();
        fwd_task.await.unwrap().unwrap();
    }
}

#[cfg(feature = "global")]
mod global_tests {
    use axutils_axum::global_server;
    use axutils_core::cell::GlobalError;

    use super::*;

    #[test]
    fn global_server_supports_init_take_replace_and_with_scoped() {
        let _ = global_server().take();
        assert_eq!(
            global_server().get().unwrap_err(),
            GlobalError::NotInitialized
        );

        global_server().with_scoped(health_server(), || {
            assert!(global_server().is_initialized());
            assert!(global_server().get().is_ok());
        });
        assert!(!global_server().is_initialized());

        let installed = global_server().init(health_server()).unwrap();
        assert_eq!(
            global_server().init(health_server()).unwrap_err(),
            GlobalError::AlreadyInitialized
        );
        let prev = global_server().replace(health_server()).unwrap();
        assert!(Arc::ptr_eq(&installed, &prev));
        let taken = global_server().take().unwrap();
        drop(taken);
        assert!(!global_server().is_initialized());
    }
}

#[cfg(all(feature = "tower-http", feature = "tracing"))]
mod tracing_tests {
    use std::{
        collections::BTreeSet,
        future::Future,
        io::Write,
        sync::{OnceLock, PoisonError},
    };

    use axum::extract::Path;
    use tokio::sync::{Barrier, Mutex as AsyncMutex};
    use tracing::subscriber;
    use tracing_subscriber::{
        EnvFilter, Registry,
        fmt::{self, MakeWriter},
        layer::SubscriberExt,
        reload,
    };

    use super::*;

    #[derive(Clone)]
    struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for CaptureWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for CaptureWriter {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    struct TracingHarness {
        buffer: Arc<Mutex<Vec<u8>>>,
        reload_handle: reload::Handle<EnvFilter, Registry>,
        lock: AsyncMutex<()>,
    }

    static HARNESS: OnceLock<TracingHarness> = OnceLock::new();

    /// 在单进程内复用同一个可动态重载 `EnvFilter` 的全局 `tracing_subscriber::fmt` 捕获器，
    /// 既覆盖 `axum::serve` 派生的连接任务，又兼容 `cargo test` 单进程与 `cargo nextest` 多进程运行。
    ///
    /// 注意：单进程 `cargo test` 下同二进制中其他测试的事件也可能写入共享缓冲，因此调用方
    /// 断言须绑定各自请求的唯一 `request_id` 或独特日志标记，避免按全局总行数判等。
    async fn capture_with_filter<F, Fut>(filter: &str, action: F) -> String
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = ()>,
    {
        let harness = HARNESS.get_or_init(|| {
            let buffer = Arc::new(Mutex::new(Vec::new()));
            let (filter_layer, reload_handle) = reload::Layer::new(EnvFilter::new("info"));
            let fmt_layer = fmt::layer()
                .with_ansi(false)
                .with_target(true)
                .with_writer(CaptureWriter(Arc::clone(&buffer)));
            let subscriber = tracing_subscriber::registry()
                .with(filter_layer)
                .with(fmt_layer);
            subscriber::set_global_default(subscriber).expect("install tracing subscriber once");
            TracingHarness {
                buffer,
                reload_handle,
                lock: AsyncMutex::new(()),
            }
        });

        let _guard = harness.lock.lock().await;
        harness
            .reload_handle
            .reload(EnvFilter::new(filter))
            .expect("reload env filter");
        harness
            .buffer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();

        action().await;

        let bytes = harness
            .buffer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        String::from_utf8(bytes).expect("captured tracing logs are valid utf8")
    }

    fn extract_request_id(response: &str) -> String {
        let (headers, _) = response
            .split_once("\r\n\r\n")
            .expect("http response has header/body separator");
        headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("x-request-id")
                    .then(|| value.trim().to_owned())
            })
            .expect("x-request-id header present")
    }

    #[tokio::test]
    async fn request_id_span_propagates_to_handler_and_downstream_targets_without_http_trace() {
        async fn work_handler() -> &'static str {
            tracing::error!(target: "app::biz", code = "E_BIZ", "business failure");
            tracing::warn!(target: "sqlx::query", db_op = "select", "slow sql simulated");
            "ok"
        }

        async fn panic_handler() -> &'static str {
            panic!("SENSITIVE_REQUEST_ID_PANIC")
        }

        let mut work_id = String::new();
        let mut clean_id = String::new();
        let mut panic_id = String::new();

        let logs = capture_with_filter("info", || async {
            let inner_middleware =
                middleware::from_fn(|req: Request, next: middleware::Next| async move {
                    if req.uri().path() == "/work" {
                        tracing::info!(target: "app::mw", "inner_middleware_marker");
                    }
                    next.run(req).await
                });
            let server = AxumApp::new()
                .route("/work", get(work_handler))
                .route("/clean", get(|| async { "ok" }))
                .route("/panic", get(panic_handler))
                .with_layer(inner_middleware)
                .into_server_builder()
                .unwrap()
                .with_catch_panic()
                .with_request_id()
                .build()
                .unwrap();

            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, rx) = oneshot::channel();
            let task = tokio::spawn(async move {
                server
                    .serve_with_shutdown(listener, async move {
                        let _ = rx.await;
                        ShutdownReason::Programmatic
                    })
                    .await
            });

            let work_resp = http_request(addr, "/work", "x-request-id: spoofed-span-id\r\n").await;
            assert!(work_resp.starts_with("HTTP/1.1 200"));
            work_id = extract_request_id(&work_resp);
            assert_ne!(work_id, "spoofed-span-id");

            let clean_resp = http_request(addr, "/clean", "").await;
            assert!(clean_resp.starts_with("HTTP/1.1 200"));
            clean_id = extract_request_id(&clean_resp);

            let panic_resp = http_request(addr, "/panic", "").await;
            assert!(panic_resp.starts_with("HTTP/1.1 500"));
            panic_id = extract_request_id(&panic_resp);

            tx.send(()).unwrap();
            task.await.unwrap().unwrap();
        })
        .await;

        assert!(!logs.contains("spoofed-span-id"));

        let mw_line = logs
            .lines()
            .find(|line| line.contains("app::mw") && line.contains("inner_middleware_marker"))
            .unwrap_or_else(|| panic!("missing inner middleware log in:\n{logs}"));
        assert!(mw_line.contains(&format!("http_request{{request_id=\"{work_id}\"}}")));

        let biz_line = logs
            .lines()
            .find(|line| line.contains("app::biz") && line.contains("business failure"))
            .unwrap_or_else(|| panic!("missing app::biz error log in:\n{logs}"));
        assert!(biz_line.contains(&format!("http_request{{request_id=\"{work_id}\"}}")));
        assert!(biz_line.contains("code=\"E_BIZ\""));

        let sql_line = logs
            .lines()
            .find(|line| line.contains("sqlx::query") && line.contains("slow sql simulated"))
            .unwrap_or_else(|| panic!("missing sqlx::query log in:\n{logs}"));
        assert!(sql_line.contains(&format!("http_request{{request_id=\"{work_id}\"}}")));

        // 未启用 with_http_trace 时，不产生 http request completed，且无事件请求不产生多余空 Span 日志。
        assert!(
            !logs
                .lines()
                .any(|line| line.contains(&work_id) && line.contains("http request completed"))
        );
        assert!(!logs.contains(&clean_id));

        let panic_line = logs
            .lines()
            .find(|line| line.contains(&panic_id) && line.contains("service panicked"))
            .unwrap_or_else(|| panic!("missing service panicked log with request_id in:\n{logs}"));
        assert!(panic_line.contains("axutils::axum"));
        assert!(panic_line.contains("error_kind=\"service_panic\""));
        assert!(!logs.contains("SENSITIVE_REQUEST_ID_PANIC"));
    }

    #[tokio::test]
    async fn request_id_span_survives_error_only_and_selective_env_filter() {
        async fn err_handler() -> &'static str {
            tracing::info!(target: "app::biz", "filtered_info_marker");
            tracing::error!(target: "app::biz", "fatal_error_marker");
            "ok"
        }

        async fn sql_handler() -> &'static str {
            tracing::info!(target: "app::biz", "ignored_biz_info_marker");
            tracing::debug!(target: "sqlx::query", rows = 3_u64, "sqlx_debug_marker");
            tracing::error!(target: "app::biz", "sql_path_error_marker");
            "ok"
        }

        // 1. 仅放行 error：Span 使用 ERROR 级别，不放开 axutils::axum=info 也能透传 request_id，且无空日志。
        let mut err_id = String::new();
        let mut clean_id = String::new();
        let error_logs = capture_with_filter("error", || async {
            let server = AxumApp::new()
                .route("/err", get(err_handler))
                .route("/clean", get(|| async { "ok" }))
                .into_server_builder()
                .unwrap()
                .with_request_id()
                .build()
                .unwrap();

            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, rx) = oneshot::channel();
            let task = tokio::spawn(async move {
                server
                    .serve_with_shutdown(listener, async move {
                        let _ = rx.await;
                        ShutdownReason::Programmatic
                    })
                    .await
            });

            let err_resp = http_request(addr, "/err", "").await;
            assert!(err_resp.starts_with("HTTP/1.1 200"));
            err_id = extract_request_id(&err_resp);

            let clean_resp = http_request(addr, "/clean", "").await;
            assert!(clean_resp.starts_with("HTTP/1.1 200"));
            clean_id = extract_request_id(&clean_resp);

            tx.send(()).unwrap();
            task.await.unwrap().unwrap();
        })
        .await;

        let err_line = error_logs
            .lines()
            .find(|line| line.contains("fatal_error_marker"))
            .unwrap_or_else(|| panic!("missing fatal_error_marker in:\n{error_logs}"));
        assert!(err_line.contains(&format!("http_request{{request_id=\"{err_id}\"}}")));
        assert!(!error_logs.contains("filtered_info_marker"));
        assert!(!error_logs.contains(&clean_id));

        // 2. 放行 error,sqlx::query=debug：sqlx::query 的 debug 日志同样自动带出 request_id。
        let mut sql_id = String::new();
        let selective_logs = capture_with_filter("error,sqlx::query=debug", || async {
            let server = AxumApp::new()
                .route("/sql", get(sql_handler))
                .into_server_builder()
                .unwrap()
                .with_request_id()
                .build()
                .unwrap();

            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, rx) = oneshot::channel();
            let task = tokio::spawn(async move {
                server
                    .serve_with_shutdown(listener, async move {
                        let _ = rx.await;
                        ShutdownReason::Programmatic
                    })
                    .await
            });

            let sql_resp = http_request(addr, "/sql", "").await;
            assert!(sql_resp.starts_with("HTTP/1.1 200"));
            sql_id = extract_request_id(&sql_resp);

            tx.send(()).unwrap();
            task.await.unwrap().unwrap();
        })
        .await;

        let sql_line = selective_logs
            .lines()
            .find(|line| line.contains("sqlx::query") && line.contains("sqlx_debug_marker"))
            .unwrap_or_else(|| panic!("missing sqlx_debug_marker in:\n{selective_logs}"));
        assert!(sql_line.contains(&format!("http_request{{request_id=\"{sql_id}\"}}")));

        let sql_err_line = selective_logs
            .lines()
            .find(|line| line.contains("sql_path_error_marker"))
            .unwrap_or_else(|| panic!("missing sql_path_error_marker in:\n{selective_logs}"));
        assert!(sql_err_line.contains(&format!("http_request{{request_id=\"{sql_id}\"}}")));
        assert!(!selective_logs.contains("ignored_biz_info_marker"));

        // 3. 显式配置 axutils::axum=off 可关闭请求级 Span 透传。
        let mut opt_out_id = String::new();
        let opt_out_logs = capture_with_filter("error,axutils::axum=off", || async {
            let server = AxumApp::new()
                .route("/err", get(err_handler))
                .into_server_builder()
                .unwrap()
                .with_request_id()
                .build()
                .unwrap();

            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, rx) = oneshot::channel();
            let task = tokio::spawn(async move {
                server
                    .serve_with_shutdown(listener, async move {
                        let _ = rx.await;
                        ShutdownReason::Programmatic
                    })
                    .await
            });

            let resp = http_request(addr, "/err", "").await;
            assert!(resp.starts_with("HTTP/1.1 200"));
            opt_out_id = extract_request_id(&resp);

            tx.send(()).unwrap();
            task.await.unwrap().unwrap();
        })
        .await;

        let opt_out_line = opt_out_logs
            .lines()
            .find(|line| line.contains("fatal_error_marker"))
            .unwrap_or_else(|| panic!("missing fatal_error_marker in:\n{opt_out_logs}"));
        assert!(!opt_out_line.contains(&opt_out_id));

        // 4. 全局默认 off 时显式放行 axutils::axum=error 仍可透传 request_id。
        let mut opt_in_id = String::new();
        let opt_in_logs = capture_with_filter("off,app::biz=error,axutils::axum=error", || async {
            let server = AxumApp::new()
                .route("/err", get(err_handler))
                .into_server_builder()
                .unwrap()
                .with_request_id()
                .build()
                .unwrap();

            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, rx) = oneshot::channel();
            let task = tokio::spawn(async move {
                server
                    .serve_with_shutdown(listener, async move {
                        let _ = rx.await;
                        ShutdownReason::Programmatic
                    })
                    .await
            });

            let resp = http_request(addr, "/err", "").await;
            assert!(resp.starts_with("HTTP/1.1 200"));
            opt_in_id = extract_request_id(&resp);

            tx.send(()).unwrap();
            task.await.unwrap().unwrap();
        })
        .await;

        let opt_in_line = opt_in_logs
            .lines()
            .find(|line| line.contains("fatal_error_marker"))
            .unwrap_or_else(|| panic!("missing fatal_error_marker in:\n{opt_in_logs}"));
        assert!(opt_in_line.contains(&format!("http_request{{request_id=\"{opt_in_id}\"}}")));
    }

    #[tokio::test]
    async fn concurrent_requests_do_not_cross_talk_request_ids() {
        const CONCURRENCY: usize = 8;

        async fn concurrent_handler(
            State(barrier): State<Arc<Barrier>>,
            Path(tag): Path<String>,
        ) -> &'static str {
            tracing::error!(
                target: "app::concurrent",
                stage = "before",
                req_tag = %tag,
                "concurrent_marker"
            );
            // 通过 Barrier 强制多个并发请求跨 .await 交错执行，验证 Span 上下文隔离无串扰。
            barrier.wait().await;
            task::yield_now().await;
            tracing::error!(
                target: "app::concurrent",
                stage = "after",
                req_tag = %tag,
                "concurrent_marker"
            );
            "ok"
        }

        let mut pairs: Vec<(String, String)> = Vec::new();
        let logs = capture_with_filter("error", || async {
            let barrier = Arc::new(Barrier::new(CONCURRENCY));
            let server = AxumApp::from_router(
                Router::new().route("/concurrent/{tag}", get(concurrent_handler)),
            )
            .with_state(barrier)
            .unwrap()
            .with_request_id()
            .build()
            .unwrap();

            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, rx) = oneshot::channel();
            let server_task = tokio::spawn(async move {
                server
                    .serve_with_shutdown(listener, async move {
                        let _ = rx.await;
                        ShutdownReason::Programmatic
                    })
                    .await
            });

            let mut handles = Vec::with_capacity(CONCURRENCY);
            for i in 0..CONCURRENCY {
                let tag = format!("req_tag_{i}");
                let path = format!("/concurrent/{tag}");
                handles.push(tokio::spawn(async move {
                    let resp = http_request(addr, &path, "").await;
                    assert!(resp.starts_with("HTTP/1.1 200"));
                    (tag, extract_request_id(&resp))
                }));
            }
            for handle in handles {
                pairs.push(handle.await.unwrap());
            }

            tx.send(()).unwrap();
            server_task.await.unwrap().unwrap();
        })
        .await;

        let unique_ids: BTreeSet<&str> = pairs.iter().map(|(_, id)| id.as_str()).collect();
        assert_eq!(unique_ids.len(), CONCURRENCY);

        for (tag, req_id) in &pairs {
            let expected_span = format!("http_request{{request_id=\"{req_id}\"}}");
            let tag_lines: Vec<&str> = logs
                .lines()
                .filter(|line| {
                    line.contains("app::concurrent") && line.contains(&format!("req_tag={tag}"))
                })
                .collect();
            assert_eq!(
                tag_lines.len(),
                2,
                "expected before+after logs for {tag} in:\n{logs}"
            );
            assert!(
                tag_lines
                    .iter()
                    .any(|line| line.contains("stage=\"before\""))
            );
            assert!(
                tag_lines
                    .iter()
                    .any(|line| line.contains("stage=\"after\""))
            );
            for line in tag_lines {
                assert!(line.contains(&expected_span));
                for (_, other_id) in &pairs {
                    if other_id != req_id {
                        assert!(!line.contains(other_id));
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn http_trace_and_catch_panic_redact_query_headers_and_payload() {
        async fn panic_route() -> &'static str {
            panic!("SENSITIVE_TRACE_PANIC")
        }

        let mut ok_id = String::new();
        let mut panic_id = String::new();
        let mut missing_id = String::new();

        let logs = capture_with_filter("info", || async {
            let server = AxumApp::new()
                .route("/items/{id}", get(|| async { "ok" }))
                .route("/panic", get(panic_route))
                .into_server_builder()
                .unwrap()
                .with_catch_panic()
                .with_http_trace()
                .build()
                .unwrap();

            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx, rx) = oneshot::channel();
            let task = tokio::spawn(async move {
                server
                    .serve_with_shutdown(listener, async move {
                        let _ = rx.await;
                        ShutdownReason::Programmatic
                    })
                    .await
            });

            let ok_resp = http_request(
                addr,
                "/items/42?secret_query=hidden",
                "x-secret: header-secret\r\n",
            )
            .await;
            assert!(ok_resp.starts_with("HTTP/1.1 200"));
            ok_id = extract_request_id(&ok_resp);

            let panic_resp = http_request(addr, "/panic", "").await;
            assert!(panic_resp.starts_with("HTTP/1.1 500"));
            panic_id = extract_request_id(&panic_resp);

            let missing_resp = http_request(addr, "/missing?secret_query=hidden", "").await;
            assert!(missing_resp.starts_with("HTTP/1.1 404"));
            missing_id = extract_request_id(&missing_resp);

            tx.send(()).unwrap();
            task.await.unwrap().unwrap();
        })
        .await;

        let ok_line = logs
            .lines()
            .find(|line| line.contains(&ok_id) && line.contains("http request completed"))
            .unwrap_or_else(|| panic!("missing 200 http request completed log in:\n{logs}"));
        assert!(ok_line.contains("axutils::axum"));
        assert!(ok_line.contains("method=GET"));
        assert!(ok_line.contains("matched_route=/items/{id}"));
        assert!(ok_line.contains("status=200"));
        assert!(ok_line.contains("duration_ms="));
        assert!(ok_line.contains(&format!("http_request{{request_id=\"{ok_id}\"}}")));
        // 核验 request_id 仅由外层 Span 输出一次，不再在事件字段重复。
        assert_eq!(ok_line.matches("request_id=").count(), 1);
        assert_eq!(ok_line.matches(&ok_id).count(), 1);

        let panic_event_line = logs
            .lines()
            .find(|line| line.contains(&panic_id) && line.contains("service panicked"))
            .unwrap_or_else(|| panic!("missing service panicked log in:\n{logs}"));
        assert!(panic_event_line.contains("axutils::axum"));
        assert!(panic_event_line.contains("error_kind=\"service_panic\""));
        assert!(panic_event_line.contains(&format!("http_request{{request_id=\"{panic_id}\"}}")));

        let panic_completed_line = logs
            .lines()
            .find(|line| line.contains(&panic_id) && line.contains("http request completed"))
            .unwrap_or_else(|| panic!("missing 500 http request completed log in:\n{logs}"));
        assert!(panic_completed_line.contains("matched_route=/panic"));
        assert!(panic_completed_line.contains("status=500"));
        assert_eq!(panic_completed_line.matches("request_id=").count(), 1);

        let missing_line = logs
            .lines()
            .find(|line| line.contains(&missing_id) && line.contains("http request completed"))
            .unwrap_or_else(|| panic!("missing 404 http request completed log in:\n{logs}"));
        assert!(missing_line.contains("matched_route=<unmatched>"));
        assert!(missing_line.contains("status=404"));
        assert_eq!(missing_line.matches("request_id=").count(), 1);

        assert!(!logs.contains("SENSITIVE_TRACE_PANIC"));
        assert!(!logs.contains("secret_query"));
        assert!(!logs.contains("header-secret"));
    }
}

mod headers_and_route_timeout_tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use axum::{
        body::Body,
        http::{HeaderMap, HeaderName, HeaderValue, Request, StatusCode, header},
        response::IntoResponse,
    };
    use axutils_axum::{
        TimeoutStatus,
        headers::{BearerError, append_vary, extract_bearer_token, negotiate_language},
        middleware::{preserve_headers_after_body_replacement, route_timeout_layer},
    };
    use tower::ServiceExt;

    use super::*;

    #[test]
    fn extract_bearer_token_enforces_rfc6750_and_redacts_errors() {
        let mut headers = HeaderMap::new();
        assert_eq!(extract_bearer_token(&headers), Err(BearerError::Missing));

        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer tok.abc-123"),
        );
        assert_eq!(extract_bearer_token(&headers), Ok("tok.abc-123"));

        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("bEaReR tok.mixed"),
        );
        assert_eq!(extract_bearer_token(&headers), Ok("tok.mixed"));

        headers.append(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer tok.second"),
        );
        assert_eq!(
            extract_bearer_token(&headers),
            Err(BearerError::DuplicateHeader)
        );

        for invalid in [
            "Basic dXNlcjpwYXNz",
            "Bearer",
            "Bearer ",
            "Bearer  double-space",
            "Bearer\ttab-sep",
            "Bearer tok with-space",
            "Bearer tok\twith-tab",
            "Bearer tok ",
        ] {
            let mut h = HeaderMap::new();
            h.insert(header::AUTHORIZATION, HeaderValue::from_static(invalid));
            assert_eq!(
                extract_bearer_token(&h),
                Err(BearerError::InvalidSyntax),
                "expected InvalidSyntax for {invalid:?}"
            );
        }

        let mut non_utf8 = HeaderMap::new();
        non_utf8.insert(
            header::AUTHORIZATION,
            HeaderValue::from_bytes(b"Bearer \xff\xfe").unwrap(),
        );
        assert_eq!(
            extract_bearer_token(&non_utf8),
            Err(BearerError::InvalidSyntax)
        );

        for (err, code) in [
            (BearerError::Missing, "axum_bearer_missing"),
            (BearerError::DuplicateHeader, "axum_bearer_duplicate"),
            (BearerError::InvalidSyntax, "axum_bearer_invalid_syntax"),
        ] {
            assert_eq!(err.category(), ErrorCategory::Auth);
            assert_eq!(err.error_code(), code);
            assert!(!err.is_retryable());
            assert!(err.source().is_none());
            assert!(!err.to_string().is_empty());
        }
    }

    #[test]
    fn negotiate_language_handles_specificity_qvalue_wildcards_and_heap_fallback() {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        enum Lang {
            Zh,
            En,
            Ja,
            Fr,
        }
        let supported = [
            ("zh", Lang::Zh),
            ("en", Lang::En),
            ("ja", Lang::Ja),
            ("fr", Lang::Fr),
        ];

        assert_eq!(
            negotiate_language(&HeaderMap::new(), &[], Lang::Zh),
            Lang::Zh
        );
        assert_eq!(
            negotiate_language(&HeaderMap::new(), &supported, Lang::Zh),
            Lang::Zh
        );

        // 显式 q=0 覆盖通配符 *；子标签具体度覆盖宽泛标签。
        let mut h = HeaderMap::new();
        h.insert(
            header::ACCEPT_LANGUAGE,
            HeaderValue::from_static("en;q=0, *;q=0.5"),
        );
        assert_eq!(negotiate_language(&h, &supported, Lang::Zh), Lang::Zh);

        let mut h2 = HeaderMap::new();
        h2.insert(
            header::ACCEPT_LANGUAGE,
            HeaderValue::from_static("en;q=0.2, en-US;q=0.9, zh-Hans-CN;q=0.8"),
        );
        assert_eq!(negotiate_language(&h2, &supported, Lang::Zh), Lang::En);

        // 千分位整数精度与多值头合并、非法语法忽略。
        let mut h3 = HeaderMap::new();
        h3.append(
            header::ACCEPT_LANGUAGE,
            HeaderValue::from_static("invalid_tag;q=1, fr;q=1.001, ja;q=0.125"),
        );
        h3.append(
            header::ACCEPT_LANGUAGE,
            HeaderValue::from_static("fr;q=0.126, bad-123456789;q=1"),
        );
        assert_eq!(negotiate_language(&h3, &supported, Lang::Zh), Lang::Fr);

        // 超过 8 项触发堆分配回退路径。
        let many: [(&str, usize); 10] = [
            ("aa", 0),
            ("bb", 1),
            ("cc", 2),
            ("dd", 3),
            ("ee", 4),
            ("ff", 5),
            ("gg", 6),
            ("hh", 7),
            ("ii", 8),
            ("jj", 9),
        ];
        let mut h4 = HeaderMap::new();
        h4.insert(
            header::ACCEPT_LANGUAGE,
            HeaderValue::from_static("jj;q=0.9"),
        );
        assert_eq!(negotiate_language(&h4, &many, 0), 9);
    }

    #[test]
    fn append_vary_is_idempotent_and_respects_wildcard() {
        let mut headers = HeaderMap::new();
        append_vary(&mut headers, "Accept-Language");
        append_vary(&mut headers, "accept-language");
        append_vary(&mut headers, "  ACCEPT-LANGUAGE ");
        assert_eq!(headers.get_all(header::VARY).iter().count(), 1);

        append_vary(&mut headers, "Origin");
        assert_eq!(headers.get_all(header::VARY).iter().count(), 2);

        // 已含逗号分隔项时不重复追加。
        let mut comma = HeaderMap::new();
        comma.insert(
            header::VARY,
            HeaderValue::from_static("Origin, Accept-Encoding"),
        );
        append_vary(&mut comma, "accept-encoding");
        assert_eq!(comma.get_all(header::VARY).iter().count(), 1);

        // 已含 * 时跳过任何追加；非法头值或空串静默忽略。
        let mut star = HeaderMap::new();
        star.insert(header::VARY, HeaderValue::from_static("*"));
        append_vary(&mut star, "Accept-Language");
        assert_eq!(star.get_all(header::VARY).iter().count(), 1);

        let mut safe = HeaderMap::new();
        append_vary(&mut safe, "   ");
        append_vary(&mut safe, "Bad\r\nHeader");
        assert_eq!(safe.get_all(header::VARY).iter().count(), 0);
    }

    #[test]
    fn preserve_headers_after_body_replacement_keeps_multi_value_headers_and_strips_representation()
    {
        let mut source = HeaderMap::new();
        source.append(
            header::SET_COOKIE,
            HeaderValue::from_static("a=1; HttpOnly"),
        );
        source.append(header::SET_COOKIE, HeaderValue::from_static("b=2; Secure"));
        source.append(header::VARY, HeaderValue::from_static("Accept-Language"));
        source.append(header::VARY, HeaderValue::from_static("Origin"));
        source.insert(header::RETRY_AFTER, HeaderValue::from_static("7"));
        source.insert(
            HeaderName::from_static("x-request-id"),
            HeaderValue::from_static("req-1"),
        );
        source.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        source.insert(header::CONTENT_LENGTH, HeaderValue::from_static("42"));
        source.append(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        source.append(header::CONTENT_ENCODING, HeaderValue::from_static("br"));
        source.insert(
            header::TRANSFER_ENCODING,
            HeaderValue::from_static("chunked"),
        );

        let mut target = HeaderMap::new();
        target.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        preserve_headers_after_body_replacement(source, &mut target);

        let cookies: Vec<&str> = target
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(cookies, vec!["a=1; HttpOnly", "b=2; Secure"]);

        let varies: Vec<&str> = target
            .get_all(header::VARY)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(varies, vec!["Accept-Language", "Origin"]);
        assert_eq!(target[header::RETRY_AFTER], "7");
        assert_eq!(target["x-request-id"], "req-1");
        assert_eq!(target[header::CONTENT_TYPE], "application/json");
        assert!(target.get(header::CONTENT_LENGTH).is_none());
        assert!(target.get(header::CONTENT_ENCODING).is_none());
        assert!(target.get(header::TRANSFER_ENCODING).is_none());
    }

    #[tokio::test]
    async fn route_timeout_layer_returns_408_504_and_cancels_inner_future() {
        assert_eq!(
            route_timeout_layer(Duration::ZERO, TimeoutStatus::RequestTimeout).unwrap_err(),
            AxumError::InvalidConfig {
                field: "route_timeout"
            }
        );
        assert_eq!(
            route_timeout_layer(Duration::from_secs(601), TimeoutStatus::GatewayTimeout)
                .unwrap_err(),
            AxumError::InvalidConfig {
                field: "route_timeout"
            }
        );

        struct CancelFlag(Arc<AtomicBool>);
        impl Drop for CancelFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let cancelled = Arc::new(AtomicBool::new(false));
        let layer_408 =
            route_timeout_layer(Duration::from_millis(20), TimeoutStatus::RequestTimeout).unwrap();
        let layer_504 =
            route_timeout_layer(Duration::from_millis(20), TimeoutStatus::GatewayTimeout).unwrap();
        assert_eq!(layer_408.timeout(), Duration::from_millis(20));
        assert_eq!(layer_408.status(), TimeoutStatus::RequestTimeout);

        let router = Router::new()
            .route("/fast", get(|| async { "ok".into_response() }))
            .route(
                "/slow-408",
                get({
                    let cancelled = Arc::clone(&cancelled);
                    move || async move {
                        let _guard = CancelFlag(cancelled);
                        std::future::pending::<&'static str>().await
                    }
                })
                .layer(layer_408),
            )
            .route(
                "/slow-504",
                get(std::future::pending::<&'static str>).layer(layer_504),
            );

        let fast = router
            .clone()
            .oneshot(Request::builder().uri("/fast").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(fast.status(), StatusCode::OK);

        let r408 = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/slow-408")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r408.status(), StatusCode::REQUEST_TIMEOUT);
        assert!(
            cancelled.load(Ordering::SeqCst),
            "inner handler future must be dropped immediately upon timeout"
        );

        let r504 = router
            .oneshot(
                Request::builder()
                    .uri("/slow-504")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r504.status(), StatusCode::GATEWAY_TIMEOUT);
    }
}

#[cfg(feature = "tower")]
mod composable_tower_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::{
        http::{HeaderValue, StatusCode},
        response::IntoResponse,
    };
    use axutils_axum::middleware::{
        concurrency_limit_layer, preserve_headers_after_body_replacement,
    };

    use super::*;

    #[tokio::test]
    async fn inner_concurrency_limit_503_is_captured_by_outer_middleware_without_double_limiting() {
        assert_eq!(
            concurrency_limit_layer(0).unwrap_err(),
            AxumError::InvalidConfig {
                field: "max_concurrency"
            }
        );
        assert_eq!(
            concurrency_limit_layer(65_537).unwrap_err(),
            AxumError::InvalidConfig {
                field: "max_concurrency"
            }
        );

        let entered_count = Arc::new(AtomicUsize::new(0));
        let two_entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());

        let inner_limit = concurrency_limit_layer(2).unwrap();
        assert_eq!(inner_limit.max_concurrency(), 2);

        let outer_envelope =
            middleware::from_fn(|req: Request, next: middleware::Next| async move {
                let response = next.run(req).await;
                if response.status() == StatusCode::SERVICE_UNAVAILABLE {
                    let (parts, _) = response.into_parts();
                    let mut wrapped =
                        (StatusCode::SERVICE_UNAVAILABLE, "wrapped:503").into_response();
                    preserve_headers_after_body_replacement(parts.headers, wrapped.headers_mut());
                    wrapped
                        .headers_mut()
                        .insert("x-wrapped", HeaderValue::from_static("true"));
                    return wrapped;
                }
                response
            });

        // 外层 AxumConfig 故意配置 max_concurrency = 1，并显式关闭默认并发限制以防双重限流。
        let server = AxumApp::new()
            .route(
                "/work",
                get({
                    let entered_count = Arc::clone(&entered_count);
                    let two_entered = Arc::clone(&two_entered);
                    let release = Arc::clone(&release);
                    move || async move {
                        if entered_count.fetch_add(1, Ordering::SeqCst) + 1 == 2 {
                            two_entered.notify_one();
                        }
                        release.notified().await;
                        "ok"
                    }
                }),
            )
            .with_layer(outer_envelope)
            .with_layer(inner_limit)
            .into_server_builder()
            .unwrap()
            .config(AxumConfig::new().with_max_concurrency(1).unwrap())
            .without_default_concurrency_limit()
            .build()
            .unwrap();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel();
        let serving = tokio::spawn(async move {
            server
                .serve_with_shutdown(listener, async move {
                    let _ = rx.await;
                    ShutdownReason::Programmatic
                })
                .await
        });

        let req1 = tokio::spawn(http_request(addr, "/work", ""));
        let req2 = tokio::spawn(http_request(addr, "/work", ""));
        // 两个并发请求均成功进入 handler，证明外层 config.max_concurrency=1 已被关闭。
        time::timeout(Duration::from_secs(1), two_entered.notified())
            .await
            .expect("both requests must enter handler when outer default limit is disabled");

        let req3 = time::timeout(Duration::from_millis(300), http_request(addr, "/work", ""))
            .await
            .expect("3rd request must fail fast");
        assert!(req3.starts_with("HTTP/1.1 503"));
        assert!(req3.to_ascii_lowercase().contains("x-wrapped: true"));
        assert!(req3.ends_with("wrapped:503"));

        release.notify_waiters();
        assert!(req1.await.unwrap().starts_with("HTTP/1.1 200"));
        assert!(req2.await.unwrap().starts_with("HTTP/1.1 200"));

        tx.send(()).unwrap();
        serving.await.unwrap().unwrap();
    }
}

#[cfg(feature = "governor")]
mod composable_governor_tests {
    use std::num::NonZeroU32;

    use axum::{
        body::{self, Body},
        extract::ConnectInfo,
        http::{HeaderValue, Request as HttpRequest, StatusCode, header::RETRY_AFTER},
        response::IntoResponse,
    };
    use axutils_axum::middleware::{
        ConfiguredIpKeyExtractor, IpSource, governor_layer, governor_layer_with_cleanup_interval,
        preserve_headers_after_body_replacement,
    };
    use tower::ServiceExt;

    use super::*;

    #[test]
    fn configured_ip_extractor_and_client_ip_unavailable_error_contract() {
        let peer = ConfiguredIpKeyExtractor::new(IpSource::Peer);
        let fwd = ConfiguredIpKeyExtractor::new(IpSource::ForwardedHeadersUnchecked);
        assert_eq!(peer.source(), IpSource::Peer);
        assert_eq!(fwd.source(), IpSource::ForwardedHeadersUnchecked);

        let empty = HttpRequest::new(Body::empty());
        let err = peer.extract_ip(&empty).unwrap_err();
        assert_eq!(err, AxumError::ClientIpUnavailable);
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert_eq!(err.error_code(), "axum_client_ip_unavailable");
        assert!(!err.is_retryable());
        assert!(err.source().is_none());
        assert_eq!(
            fwd.extract_ip(&empty).unwrap_err(),
            AxumError::ClientIpUnavailable
        );

        let spoofed = HttpRequest::builder()
            .header("x-forwarded-for", "203.0.113.10")
            .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 5000))))
            .body(Body::empty())
            .unwrap();
        assert_eq!(peer.extract_ip(&spoofed), Ok(Ipv4Addr::LOCALHOST.into()));
        assert_eq!(
            fwd.extract_ip(&spoofed),
            Ok(Ipv4Addr::new(203, 0, 113, 10).into())
        );

        // 转发头缺失时 ForwardedHeadersUnchecked 回退到 TCP peer IP。
        let peer_only = HttpRequest::builder()
            .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 5001))))
            .body(Body::empty())
            .unwrap();
        assert_eq!(fwd.extract_ip(&peer_only), Ok(Ipv4Addr::LOCALHOST.into()));

        // 参数边界与脱敏 Debug 核验。
        assert!(governor_layer(Duration::ZERO, NonZeroU32::MIN, IpSource::Peer).is_err());
        assert!(
            governor_layer(
                Duration::from_secs(1),
                NonZeroU32::new(65_537).unwrap(),
                IpSource::Peer
            )
            .is_err()
        );
        assert!(
            governor_layer_with_cleanup_interval(
                Duration::from_secs(1),
                NonZeroU32::MIN,
                IpSource::Peer,
                Duration::ZERO
            )
            .is_err()
        );

        let (gov, cleanup, handle) =
            governor_layer(Duration::from_secs(5), NonZeroU32::MIN, IpSource::Peer).unwrap();
        assert_eq!(gov.ip_source(), IpSource::Peer);
        assert_eq!(gov.replenish_interval(), Duration::from_secs(5));
        assert_eq!(gov.burst(), NonZeroU32::MIN);
        assert_eq!(cleanup.cleanup_interval(), Duration::from_secs(60));
        assert!(!cleanup.is_stopped());
        assert!(format!("{gov:?}").contains("ConfiguredGovernorLayer"));
        assert!(format!("{cleanup:?}").contains("GovernorCleanupLayer"));
        assert!(format!("{handle:?}").contains("GovernorCleanupHandle"));
        handle.stop();
        assert!(handle.is_stopped());
        assert!(cleanup.is_stopped());
    }

    #[tokio::test]
    async fn inner_governor_429_is_captured_by_outer_envelope_and_handle_stops_on_shutdown() {
        let (gov_peer, cleanup_peer, handle_peer) = governor_layer_with_cleanup_interval(
            Duration::from_secs(60),
            NonZeroU32::MIN,
            IpSource::Peer,
            Duration::from_millis(20),
        )
        .unwrap();
        let cleanup_observer = cleanup_peer.clone();

        let outer_envelope =
            middleware::from_fn(|req: Request, next: middleware::Next| async move {
                let response = next.run(req).await;
                if response.status() == StatusCode::TOO_MANY_REQUESTS {
                    let (parts, _) = response.into_parts();
                    let mut wrapped =
                        (StatusCode::TOO_MANY_REQUESTS, "wrapped:429").into_response();
                    preserve_headers_after_body_replacement(parts.headers, wrapped.headers_mut());
                    wrapped
                        .headers_mut()
                        .insert("x-wrapped", HeaderValue::from_static("true"));
                    return wrapped;
                }
                response
            });

        let server = AxumApp::new()
            .route("/limited", get(|| async { "ok" }))
            .with_layer(outer_envelope)
            .with_layer(cleanup_peer)
            .with_layer(gov_peer)
            .into_server_builder()
            .unwrap()
            .with_governor_cleanup_handle(handle_peer)
            .build()
            .unwrap();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel();
        let serving = tokio::spawn(async move {
            server
                .serve_with_shutdown(listener, async move {
                    let _ = rx.await;
                    ShutdownReason::Programmatic
                })
                .await
        });

        assert!(!cleanup_observer.is_stopped());
        assert!(
            http_request(addr, "/limited", "x-forwarded-for: 198.51.100.1\r\n")
                .await
                .starts_with("HTTP/1.1 200")
        );
        // Peer 模式必须忽略伪造 X-Forwarded-For，第二次请求被限流且由外层捕获并保留 Retry-After。
        let limited = http_request(addr, "/limited", "x-forwarded-for: 198.51.100.2\r\n").await;
        assert!(limited.starts_with("HTTP/1.1 429"));
        assert!(limited.to_ascii_lowercase().contains("retry-after:"));
        assert!(limited.to_ascii_lowercase().contains("x-wrapped: true"));
        assert!(limited.ends_with("wrapped:429"));

        tx.send(()).unwrap();
        serving.await.unwrap().unwrap();
        assert!(
            cleanup_observer.is_stopped(),
            "registered GovernorCleanupHandle must stop automatically upon server shutdown"
        );
    }

    #[tokio::test]
    async fn composable_governor_forwarded_headers_and_conservative_retry_after() {
        let (gov_fwd, cleanup_fwd, handle_fwd) = governor_layer(
            Duration::from_millis(1900),
            NonZeroU32::MIN,
            IpSource::ForwardedHeadersUnchecked,
        )
        .unwrap();
        let router = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(gov_fwd)
            .layer(cleanup_fwd);

        let req_ip1 = || {
            HttpRequest::builder()
                .header("x-forwarded-for", "192.0.2.10")
                .body(Body::empty())
                .unwrap()
        };
        let req_ip2 = HttpRequest::builder()
            .header("x-forwarded-for", "192.0.2.11")
            .body(Body::empty())
            .unwrap();

        assert_eq!(
            router.clone().oneshot(req_ip1()).await.unwrap().status(),
            StatusCode::OK
        );
        assert_eq!(
            router.clone().oneshot(req_ip2).await.unwrap().status(),
            StatusCode::OK
        );
        let limited = router.clone().oneshot(req_ip1()).await.unwrap();
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(limited.headers()[RETRY_AFTER], "2");
        assert_eq!(
            body::to_bytes(limited.into_body(), 1024).await.unwrap(),
            "rate limit exceeded"
        );

        // 缺少任何 IP 来源返回脱敏 500。
        let missing = router
            .oneshot(HttpRequest::new(Body::empty()))
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            body::to_bytes(missing.into_body(), 1024).await.unwrap(),
            "rate limit integration error"
        );
        drop(handle_fwd);
    }
}

#[cfg(feature = "pagination")]
mod pagination_tests {
    use std::str::FromStr;

    use axutils_axum::pagination::{
        DEFAULT_SORT_MAX_BYTES, Page, Pagination, SortDirection, SortOrder, SortParseError,
        deserialize_positive_or_default_i64, deserialize_sort, parse_sort,
    };
    use serde::Deserialize;

    use super::*;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum SortField {
        Id,
        CreatedAt,
        Score,
    }

    impl FromStr for SortField {
        type Err = ();

        fn from_str(value: &str) -> Result<Self, Self::Err> {
            match value {
                "id" => Ok(Self::Id),
                "created_at" => Ok(Self::CreatedAt),
                "score" => Ok(Self::Score),
                _ => Err(()),
            }
        }
    }

    #[test]
    fn parse_sort_enforces_whitelist_bounds_and_redacted_errors() {
        let parsed = parse_sort::<SortField>("created_at:desc,id:asc,score:desc", 64).unwrap();
        assert_eq!(
            parsed,
            vec![
                SortOrder {
                    field: SortField::CreatedAt,
                    direction: SortDirection::Desc,
                },
                SortOrder {
                    field: SortField::Id,
                    direction: SortDirection::Asc,
                },
                SortOrder {
                    field: SortField::Score,
                    direction: SortDirection::Desc,
                },
            ]
        );
        assert_eq!(SortDirection::Asc.as_str(), "asc");
        assert_eq!(SortDirection::Desc.as_str(), "desc");

        // 精确字节边界测试。
        assert!(parse_sort::<SortField>("id:asc", 6).is_ok());
        assert_eq!(
            parse_sort::<SortField>("id:asc", 5),
            Err(SortParseError::TooLong)
        );
        assert_eq!(parse_sort::<SortField>("", 64), Err(SortParseError::Empty));
        assert_eq!(
            parse_sort::<SortField>("id:asc ", 64),
            Err(SortParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_sort::<SortField>("id:asc\0", 64),
            Err(SortParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_sort::<SortField>("id_no_colon", 64),
            Err(SortParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_sort::<SortField>("id:asc,", 64),
            Err(SortParseError::InvalidSyntax)
        );
        assert_eq!(
            parse_sort::<SortField>(":asc", 64),
            Err(SortParseError::EmptyField)
        );
        assert_eq!(
            parse_sort::<SortField>("secret_sql_col:asc", 64),
            Err(SortParseError::UnknownField)
        );
        assert_eq!(
            parse_sort::<SortField>("id:asc,id:desc", 64),
            Err(SortParseError::DuplicateField)
        );
        assert_eq!(
            parse_sort::<SortField>("id:ASC", 64),
            Err(SortParseError::InvalidDirection)
        );
        assert_eq!(
            parse_sort::<SortField>("id:asc:extra", 64),
            Err(SortParseError::InvalidDirection)
        );

        let error_cases = [
            (SortParseError::Empty, "axum_sort_empty"),
            (SortParseError::TooLong, "axum_sort_too_long"),
            (SortParseError::InvalidSyntax, "axum_sort_invalid_syntax"),
            (SortParseError::EmptyField, "axum_sort_empty_field"),
            (SortParseError::UnknownField, "axum_sort_unknown_field"),
            (SortParseError::DuplicateField, "axum_sort_duplicate_field"),
            (
                SortParseError::InvalidDirection,
                "axum_sort_invalid_direction",
            ),
        ];
        for (err, code) in error_cases {
            assert_eq!(err.category(), ErrorCategory::InvalidInput);
            assert_eq!(err.error_code(), code);
            assert!(!err.is_retryable());
            assert!(err.source().is_none());
            assert!(!err.to_string().is_empty());
        }
    }

    #[test]
    fn serde_sort_and_positive_integer_deserializers_handle_flatten_and_overflow() {
        const fn default_one() -> i64 {
            1
        }
        const fn default_twenty() -> i64 {
            20
        }

        #[derive(Debug, Deserialize)]
        struct PageQuery {
            #[serde(
                default = "default_one",
                deserialize_with = "deserialize_positive_or_default_i64::<_, 1>"
            )]
            page: i64,
            #[serde(
                default = "default_twenty",
                deserialize_with = "deserialize_positive_or_default_i64::<_, 20>"
            )]
            page_size: i64,
            #[serde(default, deserialize_with = "deserialize_sort")]
            sort: Vec<SortOrder<SortField>>,
        }

        #[derive(Debug, Deserialize)]
        struct WrappedQuery {
            #[serde(flatten)]
            paging: PageQuery,
            keyword: Option<String>,
        }

        let empty: WrappedQuery = serde_urlencoded::from_str("").unwrap();
        assert_eq!(empty.paging.page, 1);
        assert_eq!(empty.paging.page_size, 20);
        assert!(empty.paging.sort.is_empty());
        assert_eq!(empty.keyword, None);

        // 空串、0、负数与 i64::MIN 归一为默认值；正整数（含超大值）原样透传不硬编码 9999 上限。
        let normalized: WrappedQuery = serde_urlencoded::from_str(
            "page=&page_size=-9223372036854775808&sort=score:desc,id:asc&keyword=rust",
        )
        .unwrap();
        assert_eq!(normalized.paging.page, 1);
        assert_eq!(normalized.paging.page_size, 20);
        assert_eq!(normalized.paging.sort.len(), 2);
        assert_eq!(normalized.keyword.as_deref(), Some("rust"));

        let large: PageQuery =
            serde_urlencoded::from_str("page=0&page_size=9223372036854775807").unwrap();
        assert_eq!(large.page, 1);
        assert_eq!(large.page_size, i64::MAX);

        // JSON 整数与字符串输入均兼容。
        let json_q: PageQuery = serde_json::from_str(r#"{"page": -3, "page_size": 50}"#).unwrap();
        assert_eq!(json_q.page, 1);
        assert_eq!(json_q.page_size, 50);

        // 溢出与非法字符严格拒绝，且错误文本绝不回显原始输入。
        for bad_query in [
            "page=9223372036854775808",
            "page=-9223372036854775809",
            "page=+1",
            "page=%201",
            "page=SECRET_TOKEN_XYZ",
            "page=null",
            "page=1.5",
        ] {
            let err = serde_urlencoded::from_str::<PageQuery>(bad_query)
                .unwrap_err()
                .to_string();
            assert!(!err.contains("SECRET_TOKEN_XYZ"), "leaked raw input: {err}");
        }

        let bad_sort = serde_urlencoded::from_str::<PageQuery>("sort=SECRET_COL_LEAK:asc")
            .unwrap_err()
            .to_string();
        assert!(!bad_sort.contains("SECRET_COL_LEAK"));

        let too_long_sort = format!("sort=id:asc,{}", "a".repeat(DEFAULT_SORT_MAX_BYTES));
        assert!(serde_urlencoded::from_str::<PageQuery>(&too_long_sort).is_err());

        assert!(serde_json::from_str::<PageQuery>(r#"{"page": 9223372036854775808}"#).is_err());
    }

    #[test]
    fn pagination_checked_offset_and_page_container_cover_overflow_bounds() {
        assert_eq!(Pagination::new(1, 20).checked_offset(), Some(0));
        assert_eq!(Pagination::new(3, 20).checked_offset(), Some(40));
        assert_eq!(Pagination::new(0, 20).checked_offset(), None);
        assert_eq!(Pagination::new(-5, 20).checked_offset(), None);
        assert_eq!(Pagination::new(1, 0).checked_offset(), None);
        assert_eq!(Pagination::new(1, -10).checked_offset(), None);
        assert_eq!(
            Pagination::new(2, i64::MAX).checked_offset(),
            Some(i64::MAX)
        );
        assert_eq!(Pagination::new(3, i64::MAX).checked_offset(), None);
        assert_eq!(Pagination::new(i64::MAX, 2).checked_offset(), None);

        let pagination = Pagination::new(2, 10);
        let page = Page::new(vec!["a", "b"], 12, pagination);
        assert_eq!(page.items, vec!["a", "b"]);
        assert_eq!(page.total, 12);
        assert_eq!(page.pagination, pagination);
        assert_eq!(page.clone(), page);

        // limit_and_offset & Page::{total_pages, has_next, map}
        assert_eq!(Pagination::new(2, 20).limit_and_offset(100), Some((20, 20)));
        assert_eq!(Pagination::new(2, 101).limit_and_offset(100), None);
        assert_eq!(Pagination::new(1, 20).limit_and_offset(0), None);
        assert_eq!(Pagination::new(0, 20).limit_and_offset(100), None);

        let p1 = Page::new(vec![1_i32, 2], 25, Pagination::new(1, 10));
        assert_eq!(p1.total_pages(), 3);
        assert!(p1.has_next());
        let p3 = Page::new(vec![5_i32], 25, Pagination::new(3, 10));
        assert_eq!(p3.total_pages(), 3);
        assert!(!p3.has_next());
        let empty = Page::<i32>::new(vec![], 0, Pagination::new(1, 10));
        assert_eq!(empty.total_pages(), 0);
        assert!(!empty.has_next());
        let mapped = p1.map(|x| x * 10);
        assert_eq!(mapped.items, vec![10, 20]);
        assert_eq!(mapped.total, 25);
    }
}

#[cfg(feature = "tower-http")]
#[tokio::test]
async fn v410_into_router_server_router_and_middleware_request_id() {
    use axum::{
        body::{Body, to_bytes},
        http::StatusCode,
    };
    use axutils_axum::middleware::request_id;
    use tower::ServiceExt as _;

    async fn echo_id(req: Request) -> String {
        request_id(&req).unwrap_or("none").to_owned()
    }

    let router = AxumApp::new()
        .route("/rid", get(echo_id))
        .into_server_builder()
        .unwrap()
        .with_request_id()
        .into_router();

    let resp = router
        .oneshot(Request::builder().uri("/rid").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let header_id = resp
        .headers()
        .get("x-request-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let body = to_bytes(resp.into_body(), 1024).await.unwrap();
    assert_eq!(String::from_utf8(body.to_vec()).unwrap(), header_id);

    let server = AxumApp::new()
        .route("/ping", get(|| async { "pong" }))
        .into_server_builder()
        .unwrap()
        .build()
        .unwrap();
    let pong_resp = server
        .router()
        .clone()
        .oneshot(Request::builder().uri("/ping").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(pong_resp.status(), StatusCode::OK);
}
