#![cfg(feature = "http-json")]

use std::io::ErrorKind;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use axutils::http::{HttpClient, HttpConfig, HttpError, HttpRequestOptions, RetryPolicy};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, PartialEq)]
struct Reply {
    ok: bool,
}

#[derive(Serialize)]
struct Query {
    page: u32,
    keyword: String,
}

#[derive(Serialize)]
struct Payload {
    value: String,
}

type CapturedRequests = Arc<Mutex<Vec<Vec<u8>>>>;

struct TestServer {
    wake_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    done: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn wake_if_needed(&self) {
        let finished = *self
            .done
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !finished {
            self.stop.store(true, Ordering::Release);
            let _ = TcpStream::connect_timeout(&self.wake_addr, Duration::from_millis(200));
        }
    }

    fn join(mut self) -> thread::Result<()> {
        let (lock, cvar) = &*self.done;
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (guard, _) = cvar
            .wait_timeout_while(guard, Duration::from_secs(5), |finished| !*finished)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !*guard {
            drop(guard);
            self.wake_if_needed();
        } else {
            drop(guard);
        }
        self.handle
            .take()
            .map(thread::JoinHandle::join)
            .unwrap_or(Ok(()))
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if self.handle.is_some() {
            self.wake_if_needed();
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }
}

fn spawn_server(expected_requests: usize) -> (String, CapturedRequests, TestServer) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind test server");
    let local_addr = listener.local_addr().expect("server address");
    let address = format!("http://{local_addr}");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&requests);
    let stop = Arc::new(AtomicBool::new(false));
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let worker_stop = Arc::clone(&stop);
    let worker_done = Arc::clone(&done);
    let handle = thread::spawn(move || {
        struct DoneGuard(Arc<(Mutex<bool>, Condvar)>);
        impl Drop for DoneGuard {
            fn drop(&mut self) {
                let mut finished = self
                    .0
                    .0
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *finished = true;
                self.0.1.notify_all();
            }
        }
        let _done_guard = DoneGuard(worker_done);

        for received in 0..expected_requests {
            let (mut stream, _) = listener
                .accept()
                .unwrap_or_else(|error| panic!("accept test request: {error}"));
            if worker_stop.load(Ordering::Acquire) {
                panic!("test server received {received} of {expected_requests} expected requests");
            }
            let request = read_request(&mut stream);
            let is_head = request.starts_with(b"HEAD ");
            let is_bytes = request
                .split(|byte| *byte == b'\n')
                .next()
                .is_some_and(|line| line.windows(6).any(|window| window == b"/bytes"));
            let is_invalid_json = request
                .split(|byte| *byte == b'\n')
                .next()
                .is_some_and(|line| line.windows(8).any(|window| window == b"/invalid"));
            captured
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(request);
            let body: &[u8] = if is_bytes {
                b"\x00\xffraw"
            } else if is_invalid_json {
                b"not-json"
            } else {
                br#"{"ok":true}"#
            };
            let content_type = if is_bytes {
                "application/octet-stream"
            } else {
                "application/json"
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream
                .write_all(header.as_bytes())
                .expect("write response headers");
            if !is_head {
                stream.write_all(body).expect("write response body");
            }
            stream.flush().expect("flush response");
        }
    });
    (
        address,
        requests,
        TestServer {
            wake_addr: local_addr,
            stop,
            done,
            handle: Some(handle),
        },
    )
}

fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set read timeout");
    let mut request = Vec::new();
    let mut byte = [0u8; 1];
    let header_end = loop {
        let read = stream.read(&mut byte).expect("read request");
        if read == 0 {
            panic!("request ended before headers");
        }
        request.push(byte[0]);
        if request.len() >= 4 && request.ends_with(b"\r\n\r\n") {
            break request.len();
        }
        assert!(request.len() <= 64 * 1024, "request headers are too large");
    };
    let header_text = String::from_utf8_lossy(&request);
    let content_length = header_text
        .lines()
        .find_map(|line| {
            line.strip_prefix("Content-Length:")
                .or_else(|| line.strip_prefix("content-length:"))
        })
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while request.len() < header_end.saturating_add(content_length) {
        let read = stream.read(&mut byte).expect("read request body");
        if read == 0 {
            panic!("request ended before body");
        }
        request.push(byte[0]);
    }
    request
}

fn request_line(request: &[u8]) -> &str {
    let end = request
        .windows(2)
        .position(|window| window == b"\r\n")
        .expect("request line");
    std::str::from_utf8(&request[..end]).expect("UTF-8 request line")
}

fn request_headers(request: &[u8]) -> &str {
    let end = request
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("request headers");
    std::str::from_utf8(&request[..end]).expect("UTF-8 request headers")
}

fn request_body(request: &[u8]) -> &[u8] {
    let start = request
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("request body")
        + 4;
    &request[start..]
}

fn client(address: &str) -> HttpClient {
    let config = HttpConfig::builder()
        .base_url(address)
        .expect("base URL")
        .request_timeout(Duration::from_secs(2))
        .expect("request timeout")
        .connect_timeout(Duration::from_millis(500))
        .expect("connect timeout")
        .build()
        .expect("config");
    HttpClient::new(config).expect("client")
}

#[test]
fn sync_serde_methods_encode_queries_bodies_and_decode_json_or_bytes() {
    let (address, requests, server) = spawn_server(8);
    let client = client(&address);
    let query = || Query {
        page: 2,
        keyword: "rust lang".to_owned(),
    };
    let body = || Payload {
        value: "payload".to_owned(),
    };
    let options = || {
        Some(
            HttpRequestOptions::new()
                .with_header("x-test", "sync")
                .expect("header")
                .with_header("accept", "application/custom")
                .expect("accept header")
                .with_timeout(Duration::from_secs(1))
                .expect("timeout")
                .with_max_retries(1)
                .expect("retry count"),
        )
    };

    let existing_query_url = format!("{address}/get?fixed=1");
    let reply: Reply = client
        .get(existing_query_url, Some(query()), options())
        .expect("GET");
    assert_eq!(reply, Reply { ok: true });
    let reply: Reply = client.post("/post", Some(body()), options()).expect("POST");
    assert_eq!(reply, Reply { ok: true });
    let reply: Reply = client
        .delete("/delete", Some(query()), None)
        .expect("DELETE");
    assert_eq!(reply, Reply { ok: true });
    let reply: Reply = client.patch("/patch", Some(body()), None).expect("PATCH");
    assert_eq!(reply, Reply { ok: true });
    let reply: Reply = client.put("/put", Some(body()), None).expect("PUT");
    assert_eq!(reply, Reply { ok: true });
    let reply: Reply = client
        .options("/options", Some(query()), None)
        .expect("OPTIONS");
    assert_eq!(reply, Reply { ok: true });

    assert_eq!(
        client
            .get_bytes("/bytes-get", Some(query()), None)
            .expect("GET bytes"),
        b"\x00\xffraw"
    );
    assert_eq!(
        client
            .post_bytes("/bytes-post", Some(body()), None)
            .expect("POST bytes"),
        b"\x00\xffraw"
    );

    server.join().expect("server thread");
    let requests = requests
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(requests.len(), 8);
    assert!(
        request_line(&requests[0])
            .starts_with("GET /get?fixed=1&page=2&keyword=rust+lang HTTP/1.1")
    );
    assert!(request_line(&requests[1]).starts_with("POST /post HTTP/1.1"));
    assert!(
        request_line(&requests[2]).starts_with("DELETE /delete?page=2&keyword=rust+lang HTTP/1.1")
    );
    assert!(request_line(&requests[3]).starts_with("PATCH /patch HTTP/1.1"));
    assert!(request_line(&requests[4]).starts_with("PUT /put HTTP/1.1"));
    assert!(
        request_line(&requests[5])
            .starts_with("OPTIONS /options?page=2&keyword=rust+lang HTTP/1.1")
    );
    assert!(
        request_line(&requests[6]).starts_with("GET /bytes-get?page=2&keyword=rust+lang HTTP/1.1")
    );
    assert!(request_line(&requests[7]).starts_with("POST /bytes-post HTTP/1.1"));
    assert!(request_headers(&requests[0]).contains("x-test: sync"));
    assert!(request_headers(&requests[0]).contains("accept: application/custom"));
    assert!(!request_headers(&requests[0]).contains("accept: application/json"));
    assert!(request_headers(&requests[2]).contains("accept: application/json"));
    assert!(request_headers(&requests[1]).contains("content-type: application/json"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(request_body(&requests[1])).expect("POST JSON"),
        serde_json::json!({"value": "payload"})
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(request_body(&requests[3]))
            .expect("PATCH JSON"),
        serde_json::json!({"value": "payload"})
    );
}

#[test]
fn serde_shortcuts_validate_missing_base_urls_and_prefer_absolute_urls() {
    let no_base_client = HttpClient::new(HttpConfig::default()).expect("client");
    let error = no_base_client
        .get::<Reply, _>("/relative", None::<()>, None)
        .expect_err("relative URL without base URL must fail");
    assert_eq!(error, HttpError::InvalidUrl);

    let (address, requests, server) = spawn_server(2);
    let absolute_url = format!("{address}/absolute");
    let reply: Reply = no_base_client
        .get(absolute_url.clone(), None::<()>, None)
        .expect("absolute URL without base URL");
    assert_eq!(reply, Reply { ok: true });

    let configured_client = HttpClient::new(
        HttpConfig::builder()
            .base_url("http://127.0.0.1:1/")
            .expect("base URL")
            .build()
            .expect("config"),
    )
    .expect("client");
    let reply: Reply = configured_client
        .get(absolute_url, None::<()>, None)
        .expect("absolute URL must take precedence over base URL");
    assert_eq!(reply, Reply { ok: true });

    server.join().expect("server thread");
    let requests = requests
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(requests.len(), 2);
    assert!(request_line(&requests[0]).starts_with("GET /absolute HTTP/1.1"));
    assert!(request_line(&requests[1]).starts_with("GET /absolute HTTP/1.1"));
}

#[test]
fn serde_shortcuts_return_stable_serialization_errors() {
    use serde::ser::{Error as SerdeError, Serializer};

    struct FailingSerialize;

    impl Serialize for FailingSerialize {
        fn serialize<S>(&self, _serializer: S) -> Result<S::Ok, S::Error>
        where
            S: Serializer,
        {
            Err(S::Error::custom("secret serializer detail"))
        }
    }

    let client = client("http://127.0.0.1:1");
    assert_eq!(
        client
            .post::<Reply, _>("http://127.0.0.1:1", Some(FailingSerialize), None)
            .expect_err("body serialization should fail"),
        HttpError::JsonSerialize
    );
    assert_eq!(
        client
            .get::<Reply, _>("http://127.0.0.1:1", Some(FailingSerialize), None)
            .expect_err("query serialization should fail"),
        HttpError::QuerySerialize
    );
}

#[test]
fn serde_shortcuts_reject_sensitive_header_override() {
    let config = HttpConfig::builder()
        .with_default_header("authorization", "Bearer default")
        .expect("default authorization header")
        .build()
        .expect("config");
    let client = HttpClient::new(config).expect("client");
    let options = HttpRequestOptions::new()
        .with_header("authorization", "Bearer override")
        .expect("request authorization header");

    let error = client
        .get::<Reply, _>("http://127.0.0.1:1", None::<()>, Some(options))
        .expect_err("sensitive default header must not be overridden");
    assert_eq!(error, HttpError::DuplicateSensitiveHeader);
}

#[test]
fn serde_shortcuts_hide_json_decode_details() {
    let (address, _requests, server) = spawn_server(1);
    let client = client(&address);
    let error = client
        .get::<Reply, _>("/invalid", None::<()>, None)
        .expect_err("invalid JSON should fail");
    assert_eq!(error, HttpError::JsonDeserialize);
    assert!(!error.to_string().contains("not-json"));
    server.join().expect("server thread");
}

#[test]
fn serde_shortcuts_reject_empty_userinfo_before_normalization() {
    let (listener, client, address) = invalid_url_fixture();
    for userinfo in ["@", ":@"] {
        let url = format!("http://{userinfo}{address}/query");
        for query in [None, Some([("page", "1")])] {
            assert_eq!(
                client.get::<Reply, _>(&url, query, None).unwrap_err(),
                HttpError::InvalidUrl
            );
            assert_eq!(
                client.get_bytes(&url, query, None).unwrap_err(),
                HttpError::InvalidUrl
            );
        }
        assert_eq!(
            client
                .post::<Reply, _>(&url, Some(["body"]), None)
                .unwrap_err(),
            HttpError::InvalidUrl
        );
    }
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[cfg(feature = "http-async")]
#[tokio::test]
async fn async_serde_shortcuts_reject_empty_userinfo_before_normalization() {
    let (listener, client, address) = invalid_url_fixture();
    for userinfo in ["@", ":@"] {
        let url = format!("http://{userinfo}{address}/query");
        for query in [None, Some([("page", "1")])] {
            assert_eq!(
                client
                    .get_async::<Reply, _>(&url, query, None)
                    .await
                    .unwrap_err(),
                HttpError::InvalidUrl
            );
            assert_eq!(
                client.get_bytes_async(&url, query, None).await.unwrap_err(),
                HttpError::InvalidUrl
            );
        }
        assert_eq!(
            client
                .post_async::<Reply, _>(&url, Some(["body"]), None)
                .await
                .unwrap_err(),
            HttpError::InvalidUrl
        );
    }
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

fn invalid_url_fixture() -> (TcpListener, HttpClient, String) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let config = HttpConfig::builder()
        .request_timeout(Duration::from_millis(100))
        .unwrap()
        .retry_policy(RetryPolicy::default().with_max_retries(1).unwrap())
        .build()
        .unwrap();
    (listener, HttpClient::new(config).unwrap(), address)
}

#[test]
fn head_shortcuts_preserve_empty_body_and_json_error_contract() {
    use axutils::http::{HttpMethod, HttpRequest};

    let (address, requests, server) = spawn_server(3);
    let client = client(&address);
    assert_eq!(
        client
            .head::<Reply, _>("/head", None::<()>, None)
            .unwrap_err(),
        HttpError::JsonDeserialize
    );
    assert!(
        client
            .head_bytes("/head", None::<()>, None)
            .unwrap()
            .is_empty()
    );
    let response = client
        .execute(HttpRequest::new(HttpMethod::Head, "/head").unwrap())
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers().contains("content-length"));
    assert!(response.body().is_empty());
    server.join().unwrap();
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request_line(request).starts_with("HEAD /head HTTP/1.1"))
    );
}

#[cfg(feature = "http-async")]
#[tokio::test]
async fn async_head_shortcuts_preserve_empty_body_and_json_error_contract() {
    use axutils::http::{HttpMethod, HttpRequest};

    let (address, requests, server) = spawn_server(3);
    let client = client(&address);
    assert_eq!(
        client
            .head_async::<Reply, _>("/head", None::<()>, None)
            .await
            .unwrap_err(),
        HttpError::JsonDeserialize
    );
    assert!(
        client
            .head_bytes_async("/head", None::<()>, None)
            .await
            .unwrap()
            .is_empty()
    );
    let response = client
        .execute_async(HttpRequest::new(HttpMethod::Head, "/head").unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers().contains("content-length"));
    assert!(response.body().is_empty());
    server.join().unwrap();
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request_line(request).starts_with("HEAD /head HTTP/1.1"))
    );
}

#[cfg(feature = "http-async")]
#[tokio::test]
async fn async_serde_methods_cover_common_verbs_and_bytes() {
    let (address, requests, server) = spawn_server(8);
    let client = client(&address);
    let query = || Query {
        page: 3,
        keyword: "async".to_owned(),
    };
    let body = || Payload {
        value: "async-body".to_owned(),
    };

    let reply: Reply = client
        .get_async("/get", Some(query()), None)
        .await
        .expect("GET");
    assert_eq!(reply, Reply { ok: true });
    let reply: Reply = client
        .post_async("/post", Some(body()), None)
        .await
        .expect("POST");
    assert_eq!(reply, Reply { ok: true });
    let reply: Reply = client
        .delete_async("/delete", Some(query()), None)
        .await
        .expect("DELETE");
    assert_eq!(reply, Reply { ok: true });
    let reply: Reply = client
        .patch_async("/patch", Some(body()), None)
        .await
        .expect("PATCH");
    assert_eq!(reply, Reply { ok: true });
    let reply: Reply = client
        .put_async("/put", Some(body()), None)
        .await
        .expect("PUT");
    assert_eq!(reply, Reply { ok: true });
    let reply: Reply = client
        .options_async("/options", Some(query()), None)
        .await
        .expect("OPTIONS");
    assert_eq!(reply, Reply { ok: true });

    assert_eq!(
        client
            .get_bytes_async("/bytes-get", Some(query()), None)
            .await
            .expect("GET bytes"),
        b"\x00\xffraw"
    );
    assert_eq!(
        client
            .post_bytes_async("/bytes-post", Some(body()), None)
            .await
            .expect("POST bytes"),
        b"\x00\xffraw"
    );

    server.join().expect("server thread");
    let requests = requests
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(requests.len(), 8);
    assert!(request_line(&requests[0]).starts_with("GET /get?page=3&keyword=async HTTP/1.1"));
    assert!(request_line(&requests[1]).starts_with("POST /post HTTP/1.1"));
    assert!(request_line(&requests[2]).starts_with("DELETE /delete?page=3&keyword=async HTTP/1.1"));
    assert!(
        request_line(&requests[5]).starts_with("OPTIONS /options?page=3&keyword=async HTTP/1.1")
    );
    assert!(request_headers(&requests[1]).contains("content-type: application/json"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(request_body(&requests[1]))
            .expect("async POST JSON"),
        serde_json::json!({"value": "async-body"})
    );
}
