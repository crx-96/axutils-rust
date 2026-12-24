use std::net::SocketAddr;
use std::sync::Condvar;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use super::*;

pub(super) struct TestResponse {
    pub(super) status: u16,
    pub(super) body: &'static [u8],
    pub(super) delay: Duration,
}

/// 阻塞 accept 服务的生命周期守卫：正常完成即时返回，超时或 panic 时主动唤醒并回收线程。
pub(super) struct TestServer {
    wake_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    done: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn new(
        wake_addr: SocketAddr,
        stop: Arc<AtomicBool>,
        done: Arc<(Mutex<bool>, Condvar)>,
        handle: thread::JoinHandle<()>,
    ) -> Self {
        Self {
            wake_addr,
            stop,
            done,
            handle: Some(handle),
        }
    }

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

    pub(super) fn join(mut self) -> thread::Result<()> {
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

fn mark_server_done(done: &(Mutex<bool>, Condvar)) {
    let mut finished = done
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *finished = true;
    done.1.notify_all();
}

pub(super) fn spawn_server(responses: Vec<TestResponse>) -> (String, TestServer) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind test server");
    let local_addr = listener.local_addr().expect("server address");
    let address = format!("http://{local_addr}");
    let stop = Arc::new(AtomicBool::new(false));
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let worker_stop = Arc::clone(&stop);
    let worker_done = Arc::clone(&done);
    let handle = thread::spawn(move || {
        struct DoneGuard(Arc<(Mutex<bool>, Condvar)>);
        impl Drop for DoneGuard {
            fn drop(&mut self) {
                mark_server_done(&self.0);
            }
        }
        let _done_guard = DoneGuard(worker_done);

        let expected = responses.len();
        for (received, response) in responses.into_iter().enumerate() {
            let (mut stream, _) = listener
                .accept()
                .unwrap_or_else(|error| panic!("accept test request #{received}: {error}"));
            if worker_stop.load(Ordering::Acquire) {
                panic!("test server received {received} of {expected} expected requests");
            }
            let peer = stream
                .peer_addr()
                .unwrap_or_else(|error| panic!("inspect test request #{received} peer: {error}"));
            read_request(&mut stream).unwrap_or_else(|error| {
                panic!("read test request #{received} from {peer}: {error}")
            });
            if !response.delay.is_zero() {
                thread::sleep(response.delay);
            }
            write_http_response(&mut stream, response.status, response.body, received, peer);
        }
    });
    (address, TestServer::new(local_addr, stop, done, handle))
}

fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    body: &[u8],
    received: usize,
    peer: SocketAddr,
) {
    let header = format!(
        "HTTP/1.1 {} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status,
        body.len()
    );
    if let Err(error) = stream.write_all(header.as_bytes()) {
        if is_client_disconnect(&error) {
            eprintln!(
                "test response #{received} to {peer} headers not delivered: client disconnected: {error}"
            );
            return;
        }
        panic!("write test response #{received} to {peer} headers: {error}");
    }
    if let Err(error) = stream.write_all(body) {
        if is_client_disconnect(&error) {
            eprintln!(
                "test response #{received} to {peer} body not delivered: client disconnected: {error}"
            );
            return;
        }
        panic!("write test response #{received} to {peer} body: {error}");
    }
    if let Err(error) = stream.flush() {
        if is_client_disconnect(&error) {
            eprintln!(
                "test response #{received} to {peer} flush incomplete: client disconnected: {error}"
            );
            return;
        }
        panic!("flush test response #{received} to {peer}: {error}");
    }
}

/// 受控门控并发 loopback 服务：首个到达的请求读完后发送到达信号并暂停响应，
/// 直到测试显式放行（或 Drop 兜底放行）；其余并发请求按路径即时响应，不阻塞首请求。
pub(super) struct GatedServer {
    wake_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    release: Arc<(Mutex<bool>, Condvar)>,
    arrived_rx: Option<mpsc::Receiver<String>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl GatedServer {
    /// 启动受控门控服务：`gated_path` 匹配的首请求暂停等待放行，`immediate_responses` 立即返回。
    pub(super) fn spawn(
        gated_path: &'static str,
        gated_body: &'static [u8],
        immediate_responses: Vec<(&'static str, &'static [u8])>,
    ) -> (String, Self) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind gated server");
        let local_addr = listener.local_addr().expect("gated server address");
        let address = format!("http://{local_addr}");
        let stop = Arc::new(AtomicBool::new(false));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let (arrived_tx, arrived_rx) = mpsc::channel();

        let worker_stop = Arc::clone(&stop);
        let worker_release = Arc::clone(&release);
        let immediate_map = Arc::new(immediate_responses);
        let handle = thread::spawn(move || {
            let mut conn_handles = Vec::new();
            let mut gated_seen = false;
            loop {
                let (mut stream, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(_) if worker_stop.load(Ordering::Acquire) => break,
                    Err(error) => panic!("accept gated request: {error}"),
                };
                if worker_stop.load(Ordering::Acquire) {
                    break;
                }
                let raw = match read_request(&mut stream) {
                    Ok(req) => req,
                    Err(_) if worker_stop.load(Ordering::Acquire) => break,
                    Err(error) => panic!("read gated request: {error}"),
                };
                let path = request_path(&raw);
                let peer = stream.peer_addr().expect("gated peer addr");
                if !gated_seen && path == gated_path {
                    gated_seen = true;
                    let _ = arrived_tx.send(path);
                    let release = Arc::clone(&worker_release);
                    conn_handles.push(thread::spawn(move || {
                        let (lock, cvar) = &*release;
                        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        let _ =
                            cvar.wait_timeout_while(guard, Duration::from_secs(5), |released| {
                                !*released
                            });
                        write_http_response(&mut stream, 200, gated_body, 0, peer);
                    }));
                } else {
                    let body = immediate_map
                        .iter()
                        .find_map(|&(expected_path, body)| (expected_path == path).then_some(body))
                        .unwrap_or_else(|| {
                            panic!("unexpected immediate request path on gated server: {path}")
                        });
                    conn_handles.push(thread::spawn(move || {
                        write_http_response(&mut stream, 200, body, 1, peer);
                    }));
                }
            }
            for conn in conn_handles {
                let _ = conn.join();
            }
        });

        (
            address,
            Self {
                wake_addr: local_addr,
                stop,
                release,
                arrived_rx: Some(arrived_rx),
                handle: Some(handle),
            },
        )
    }

    /// 等待被门控的首请求到达服务端并完成请求头/体读取。
    pub(super) fn wait_gated_arrived(&mut self, timeout: Duration) -> String {
        self.arrived_rx
            .take()
            .expect("gated arrival receiver already consumed")
            .recv_timeout(timeout)
            .expect("timed out waiting for gated request arrival")
    }

    /// 放行被暂停的首请求响应。
    pub(super) fn release_gated(&self) {
        let mut released = self
            .release
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *released = true;
        self.release.1.notify_all();
    }

    /// 放行、停止监听并等待全部服务端线程退出。
    pub(super) fn finish(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        self.release_gated();
        if !self.stop.swap(true, Ordering::AcqRel) {
            let _ = TcpStream::connect_timeout(&self.wake_addr, Duration::from_millis(200));
        }
        if let Some(handle) = self.handle.take() {
            handle.join().expect("gated server thread");
        }
    }
}

impl Drop for GatedServer {
    fn drop(&mut self) {
        self.release_gated();
        if !self.stop.swap(true, Ordering::AcqRel) {
            let _ = TcpStream::connect_timeout(&self.wake_addr, Duration::from_millis(200));
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn request_path(raw: &[u8]) -> String {
    let first_line = String::from_utf8_lossy(raw)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    first_line
        .split_ascii_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_owned()
}

pub(super) fn is_client_disconnect(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::BrokenPipe
            | ErrorKind::ConnectionAborted
            | ErrorKind::ConnectionReset
            | ErrorKind::NotConnected
    ) || matches!(error.raw_os_error(), Some(10053 | 10054))
}

pub(super) fn read_request(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut request = Vec::new();
    let mut byte = [0u8; 1];
    while request.len() < 64 * 1024 {
        let read = stream.read(&mut byte)?;
        if read == 0 {
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                "request ended before headers",
            ));
        }
        request.push(byte[0]);
        if request.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let header_text = String::from_utf8_lossy(&request);
    let content_length = header_text
        .lines()
        .find_map(|line| {
            line.strip_prefix("Content-Length:")
                .or_else(|| line.strip_prefix("content-length:"))
        })
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let body_start = request.len();
    let mut remaining = content_length.saturating_sub(request.len().saturating_sub(body_start));
    while remaining > 0 {
        let read = stream.read(&mut byte)?;
        if read == 0 {
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                format!("request body ended with {remaining} bytes remaining"),
            ));
        }
        remaining -= read;
    }
    Ok(request)
}

pub(super) fn spawn_observing_server(
    response: TestResponse,
) -> (String, Arc<Mutex<Vec<u8>>>, TestServer) {
    // Bind the wildcard loopback-compatible IPv4 socket so the test can use two different
    // loopback host strings without depending on platform-specific `localhost` resolution.
    let listener = TcpListener::bind(("0.0.0.0", 0)).expect("bind observing server");
    let port = listener.local_addr().expect("server address").port();
    let wake_addr = SocketAddr::from(([127, 0, 0, 1], port));
    let address = format!("http://127.0.0.1:{port}");
    let observed = Arc::new(Mutex::new(Vec::new()));
    let observed_for_thread = Arc::clone(&observed);
    let stop = Arc::new(AtomicBool::new(false));
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let worker_stop = Arc::clone(&stop);
    let worker_done = Arc::clone(&done);
    let handle = thread::spawn(move || {
        struct DoneGuard(Arc<(Mutex<bool>, Condvar)>);
        impl Drop for DoneGuard {
            fn drop(&mut self) {
                mark_server_done(&self.0);
            }
        }
        let _done_guard = DoneGuard(worker_done);

        let (mut stream, _) = listener
            .accept()
            .unwrap_or_else(|error| panic!("accept observing request: {error}"));
        if worker_stop.load(Ordering::Acquire) {
            panic!("observing server timed out");
        }
        let peer = stream.peer_addr().expect("inspect observing request peer");
        let request = read_request(&mut stream)
            .unwrap_or_else(|error| panic!("read observing request: {error}"));
        *observed_for_thread.lock().expect("observed request lock") = request;
        let header = format!(
            "HTTP/1.1 {} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            response.status,
            response.body.len()
        );
        stream
            .write_all(header.as_bytes())
            .unwrap_or_else(|error| panic!("write observing response to {peer} headers: {error}"));
        stream
            .write_all(response.body)
            .unwrap_or_else(|error| panic!("write observing response to {peer} body: {error}"));
        stream
            .flush()
            .unwrap_or_else(|error| panic!("flush observing response to {peer}: {error}"));
    });
    (
        address,
        observed,
        TestServer::new(wake_addr, stop, done, handle),
    )
}

pub(super) fn client(base_url: &str) -> HttpClient {
    let config = HttpConfig::builder()
        .base_url(base_url)
        .expect("valid base URL")
        .request_timeout(Duration::from_secs(2))
        .expect("valid timeout")
        .connect_timeout(Duration::from_millis(500))
        .expect("valid connect timeout")
        .build()
        .expect("valid HTTP config");
    HttpClient::new(config).expect("build HTTP client")
}
