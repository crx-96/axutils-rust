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
    use std::collections::BTreeMap;

    use tracing::{
        Event, Level, Metadata, Subscriber,
        field::{Field, Visit},
        span, subscriber,
    };

    use super::*;

    #[derive(Clone, Debug)]
    struct CapturedEvent {
        target: String,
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

    struct CaptureSubscriber {
        events: Arc<Mutex<Vec<CapturedEvent>>>,
    }

    impl Subscriber for CaptureSubscriber {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.target() == "axutils::axum" && metadata.level() <= &Level::INFO
        }

        fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }

        fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}

        fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}

        fn event(&self, event: &Event<'_>) {
            if event.metadata().target() != "axutils::axum" {
                return;
            }
            let mut fields = BTreeMap::new();
            event.record(&mut FieldVisitor {
                fields: &mut fields,
            });
            self.events.lock().unwrap().push(CapturedEvent {
                target: event.metadata().target().to_owned(),
                fields,
            });
        }

        fn enter(&self, _span: &span::Id) {}

        fn exit(&self, _span: &span::Id) {}
    }

    #[tokio::test]
    async fn http_trace_and_catch_panic_redact_query_headers_and_payload() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sub = CaptureSubscriber {
            events: Arc::clone(&events),
        };
        subscriber::set_global_default(sub).expect("install tracing subscriber once");

        async fn panic_route() -> &'static str {
            panic!("SENSITIVE_TRACE_PANIC")
        }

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

        assert!(
            http_request(
                addr,
                "/items/42?secret_query=hidden",
                "x-secret: header-secret\r\n"
            )
            .await
            .starts_with("HTTP/1.1 200")
        );
        assert!(
            http_request(addr, "/panic", "")
                .await
                .starts_with("HTTP/1.1 500")
        );
        assert!(
            http_request(addr, "/missing?secret_query=hidden", "")
                .await
                .starts_with("HTTP/1.1 404")
        );

        tx.send(()).unwrap();
        task.await.unwrap().unwrap();

        let guard = events.lock().unwrap();
        assert!(guard.iter().all(|ev| ev.target == "axutils::axum"));
        assert!(
            guard
                .iter()
                .any(|ev| ev.fields.get("error_kind").map(String::as_str) == Some("service_panic"))
        );
        assert!(
            guard
                .iter()
                .any(|ev| ev.fields.get("matched_route").map(String::as_str) == Some("/items/{id}"))
        );
        assert!(
            guard
                .iter()
                .any(|ev| ev.fields.get("matched_route").map(String::as_str) == Some("<unmatched>"))
        );
        let rendered = format!("{:?}", *guard);
        assert!(!rendered.contains("SENSITIVE_TRACE_PANIC"));
        assert!(!rendered.contains("secret_query"));
        assert!(!rendered.contains("header-secret"));
    }
}
