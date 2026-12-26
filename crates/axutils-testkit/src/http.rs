//! 高并发回环 HTTP/HTTPS 测试替身与门控并发合并替身。

use std::{
    fmt,
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use rustls::{ServerConfig, ServerConnection, StreamOwned};

use crate::tls;

/// HTTP 测试响应定义。
#[derive(Debug, Clone)]
pub struct HttpMockResponse {
    /// HTTP 状态码。
    pub status: u16,
    /// HTTP 原因短语。
    pub reason: String,
    /// 自定义响应头。
    pub headers: Vec<(String, String)>,
    /// 响应体字节。
    pub body: Vec<u8>,
    /// 发送响应前的延迟。
    pub delay: Duration,
}

impl HttpMockResponse {
    /// 构造 `200 OK` 响应。
    pub fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self::status(200, body)
    }

    /// 构造指定状态码响应。
    pub fn status(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            reason: "Test".to_owned(),
            headers: Vec::new(),
            body: body.into(),
            delay: Duration::ZERO,
        }
    }

    /// 构造 `application/json` 响应。
    pub fn json(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self::status(status, body).with_header("Content-Type", "application/json")
    }

    /// 追加一条响应头。
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// 设置响应延迟。
    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// 设置原因短语。
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = reason.into();
        self
    }
}

/// 测试服务端记录的 HTTP 请求快照。
#[derive(Debug, Clone)]
pub struct RecordedHttpRequest {
    /// HTTP 方法（例如 `GET`、`POST`）。
    pub method: String,
    /// 请求目标路径与查询串。
    pub path: String,
    /// 请求头键值对列表。
    pub headers: Vec<(String, String)>,
    /// 已读取的请求体字节（支持 `Content-Length` 与 `chunked`）。
    pub body: Vec<u8>,
    /// 原始请求头字节。
    pub raw_headers: Vec<u8>,
}

impl RecordedHttpRequest {
    /// 按大小写不敏感方式查找首个匹配请求头的值。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// HTTP 请求回调类型，参数为 `(request, request_index)`。
type HttpHandler = Arc<dyn Fn(&RecordedHttpRequest, usize) -> HttpMockResponse + Send + Sync>;

/// 并发连接与请求计数器。
#[derive(Debug, Default)]
struct HttpMetrics {
    /// 累计已接受 TCP 连接数。
    total_connections: AtomicUsize,
    /// 当前活跃连接数。
    active_connections: AtomicUsize,
    /// 历史峰值活跃连接数。
    peak_connections: AtomicUsize,
    /// 累计已接收有效 HTTP 请求数（等价于重试观测计数）。
    requests: AtomicUsize,
}

impl HttpMetrics {
    fn on_open(&self) {
        self.total_connections.fetch_add(1, Ordering::AcqRel);
        let active = self.active_connections.fetch_add(1, Ordering::AcqRel) + 1;
        self.peak_connections.fetch_max(active, Ordering::AcqRel);
    }

    fn on_close(&self) {
        self.active_connections.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 活跃连接 RAII 守卫。
struct ActiveGuard<'a>(&'a HttpMetrics);

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.on_close();
    }
}

/// 高并发回环 HTTP/HTTPS 测试替身。
pub struct HttpMockServer {
    /// 监听的回环地址。
    address: SocketAddr,
    /// 是否启用回环 TLS。
    use_tls: bool,
    /// 停止信号。
    stop: Arc<AtomicBool>,
    /// 连接与请求统计。
    metrics: Arc<HttpMetrics>,
    /// 已接收请求列表。
    requests: Arc<Mutex<Vec<RecordedHttpRequest>>>,
    /// 活跃连接句柄。
    active_streams: Arc<Mutex<Vec<TcpStream>>>,
    /// 后台监听线程。
    worker: Option<JoinHandle<()>>,
}

impl fmt::Debug for HttpMockServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpMockServer")
            .field("address", &self.address)
            .field("use_tls", &self.use_tls)
            .field("request_count", &self.request_count())
            .finish_non_exhaustive()
    }
}

impl HttpMockServer {
    /// 启动明文 HTTP 序列响应服务（适合重试与状态码序列测试）。
    pub fn start_sequence(responses: Vec<HttpMockResponse>) -> Self {
        Self::start_sequence_inner(responses, false)
    }

    /// 启动回环 HTTPS 序列响应服务。
    pub fn start_tls_sequence(responses: Vec<HttpMockResponse>) -> Self {
        Self::start_sequence_inner(responses, true)
    }

    /// 启动明文 HTTP 高并发回调服务。
    ///
    /// 回调参数为 `(request, request_index)`，其中 `request_index` 从 `0` 递增。
    pub fn start_handler(
        handler: impl Fn(&RecordedHttpRequest, usize) -> HttpMockResponse + Send + Sync + 'static,
    ) -> Self {
        Self::start_inner(Arc::new(handler), false)
    }

    /// 启动回环 HTTPS 高并发回调服务（使用 [`tls::loopback_server_config`]）。
    pub fn start_tls_handler(
        handler: impl Fn(&RecordedHttpRequest, usize) -> HttpMockResponse + Send + Sync + 'static,
    ) -> Self {
        Self::start_inner(Arc::new(handler), true)
    }

    /// 内部序列响应包装：超出预设长度时返回 `500`。
    fn start_sequence_inner(responses: Vec<HttpMockResponse>, use_tls: bool) -> Self {
        let responses = Arc::new(responses);
        Self::start_inner(
            Arc::new(move |_, idx| {
                responses.get(idx).cloned().unwrap_or_else(|| {
                    HttpMockResponse::status(500, b"mock response sequence exhausted".to_vec())
                })
            }),
            use_tls,
        )
    }

    /// 统一启动明文或 TLS 回环 HTTP 监听服务。
    fn start_inner(handler: HttpHandler, use_tls: bool) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("绑定 HTTP 测试服务端口");
        let address = listener.local_addr().expect("读取 HTTP 测试服务端口");
        let tls_config = use_tls.then(tls::loopback_server_config);
        let stop = Arc::new(AtomicBool::new(false));
        let metrics = Arc::new(HttpMetrics::default());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let active_streams = Arc::new(Mutex::new(Vec::new()));

        let worker_stop = Arc::clone(&stop);
        let worker_metrics = Arc::clone(&metrics);
        let worker_requests = Arc::clone(&requests);
        let worker_streams = Arc::clone(&active_streams);
        let worker = thread::spawn(move || {
            let mut handles = Vec::new();
            while !worker_stop.load(Ordering::Acquire) {
                let (stream, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(_) if worker_stop.load(Ordering::Acquire) => break,
                    Err(error) => panic!("接收 HTTP 测试连接失败: {error}"),
                };
                if worker_stop.load(Ordering::Acquire) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                if let Ok(clone) = stream.try_clone() {
                    worker_streams
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(clone);
                }
                let handler = Arc::clone(&handler);
                let metrics = Arc::clone(&worker_metrics);
                let requests = Arc::clone(&worker_requests);
                let tls_cfg = tls_config.clone();
                handles.push(thread::spawn(move || {
                    metrics.on_open();
                    let _active = ActiveGuard(&metrics);
                    if let Some(cfg) = tls_cfg {
                        serve_tls_http(stream, cfg, &handler, &metrics, &requests);
                    } else {
                        serve_plain_http(stream, &handler, &metrics, &requests);
                    }
                }));
            }
            for handle in handles {
                let _ = handle.join();
            }
        });

        Self {
            address,
            use_tls,
            stop,
            metrics,
            requests,
            active_streams,
            worker: Some(worker),
        }
    }

    /// 返回监听地址。
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// 返回基础 URL（明文为 `http://127.0.0.1:<port>`，TLS 为 `https://localhost:<port>`）。
    pub fn url(&self) -> String {
        if self.use_tls {
            format!("https://localhost:{}", self.address.port())
        } else {
            format!("http://{}", self.address)
        }
    }

    /// 返回基于 IP 字面量的 URL（可用于测试 TLS 主机名不匹配）。
    pub fn ip_url(&self) -> String {
        if self.use_tls {
            format!("https://{}", self.address)
        } else {
            format!("http://{}", self.address)
        }
    }

    /// 返回已接收有效 HTTP 请求总数。
    pub fn request_count(&self) -> usize {
        self.metrics.requests.load(Ordering::Acquire)
    }

    /// 返回已记录请求列表快照。
    pub fn requests(&self) -> Vec<RecordedHttpRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 返回累计已建立 TCP 连接数。
    pub fn total_connections(&self) -> usize {
        self.metrics.total_connections.load(Ordering::Acquire)
    }

    /// 返回当前活跃连接数。
    pub fn active_connections(&self) -> usize {
        self.metrics.active_connections.load(Ordering::Acquire)
    }

    /// 返回历史峰值活跃连接数。
    pub fn peak_active_connections(&self) -> usize {
        self.metrics.peak_connections.load(Ordering::Acquire)
    }
}

impl Drop for HttpMockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(streams) = self.active_streams.lock() {
            for stream in streams.iter() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        if self.worker.is_some() {
            let _ = TcpStream::connect_timeout(&self.address, Duration::from_millis(200));
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// 处理单个明文 HTTP 请求连接。
fn serve_plain_http(
    mut stream: TcpStream,
    handler: &HttpHandler,
    metrics: &HttpMetrics,
    requests: &Mutex<Vec<RecordedHttpRequest>>,
) {
    if let Ok(req) = read_http_request(&mut stream) {
        let idx = metrics.requests.fetch_add(1, Ordering::AcqRel);
        let response = handler(&req, idx);
        requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(req);
        if !response.delay.is_zero() {
            thread::sleep(response.delay);
        }
        let _ = write_http_response(&mut stream, &response);
    }
    let _ = stream.shutdown(Shutdown::Both);
}

/// 处理单个 TLS HTTP 请求连接（握手失败或客户端提前中止时静默退出）。
fn serve_tls_http(
    stream: TcpStream,
    config: Arc<ServerConfig>,
    handler: &HttpHandler,
    metrics: &HttpMetrics,
    requests: &Mutex<Vec<RecordedHttpRequest>>,
) {
    let Ok(conn) = ServerConnection::new(config) else {
        return;
    };
    let mut tls_stream = StreamOwned::new(conn, stream);
    if let Ok(req) = read_http_request(&mut tls_stream) {
        let idx = metrics.requests.fetch_add(1, Ordering::AcqRel);
        let response = handler(&req, idx);
        requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(req);
        if !response.delay.is_zero() {
            thread::sleep(response.delay);
        }
        let _ = write_http_response(&mut tls_stream, &response);
        tls_stream.conn.send_close_notify();
        let _ = tls_stream.flush();
    }
    let _ = tls_stream.sock.shutdown(Shutdown::Both);
}

/// 读取并解析一条 HTTP/1.1 请求（支持 `Content-Length` 与 `Transfer-Encoding: chunked`）。
fn read_http_request<S: Read>(stream: &mut S) -> io::Result<RecordedHttpRequest> {
    let mut raw = Vec::new();
    let mut byte = [0u8; 1];
    while raw.len() < 64 * 1024 {
        let read = stream.read(&mut byte)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "request ended before headers",
            ));
        }
        raw.push(byte[0]);
        if raw.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let header_text = String::from_utf8_lossy(&raw);
    let mut lines = header_text.lines();
    let start_line = lines.next().unwrap_or_default();
    let mut parts = start_line.split_ascii_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();

    let mut headers = Vec::new();
    let mut content_length = 0usize;
    let mut is_chunked = false;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_owned();
            let value = value.trim().to_owned();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse::<usize>().unwrap_or(0).min(16 * 1024 * 1024);
            } else if name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
            headers.push((name, value));
        }
    }

    let body = if is_chunked {
        read_chunked_body(stream)?
    } else if content_length > 0 {
        let mut buf = vec![0u8; content_length];
        stream.read_exact(&mut buf)?;
        buf
    } else {
        Vec::new()
    };

    Ok(RecordedHttpRequest {
        method,
        path,
        headers,
        body,
        raw_headers: raw,
    })
}

/// 读取 `Transfer-Encoding: chunked` 请求体（上限 16 MiB）。
fn read_chunked_body<S: Read>(stream: &mut S) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let mut size_line = Vec::new();
        while size_line.len() < 128 {
            if stream.read(&mut byte)? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated chunk size",
                ));
            }
            size_line.push(byte[0]);
            if size_line.ends_with(b"\r\n") {
                break;
            }
        }
        let size_str = std::str::from_utf8(&size_line)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk header"))?
            .trim();
        let size_hex = size_str.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk length"))?;
        if size == 0 {
            let mut trailer = [0u8; 2];
            let _ = stream.read_exact(&mut trailer);
            break;
        }
        if out.len().saturating_add(size) > 16 * 1024 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "chunked body exceeds limit",
            ));
        }
        let start = out.len();
        out.resize(start + size, 0);
        stream.read_exact(&mut out[start..])?;
        let mut crlf = [0u8; 2];
        stream.read_exact(&mut crlf)?;
    }
    Ok(out)
}

/// 写出 HTTP/1.1 响应报文并刷新。
fn write_http_response<S: Write>(stream: &mut S, response: &HttpMockResponse) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", response.status, response.reason);
    let mut has_content_length = false;
    let mut has_connection = false;
    for (name, value) in &response.headers {
        if name.eq_ignore_ascii_case("content-length") {
            has_content_length = true;
        } else if name.eq_ignore_ascii_case("connection") {
            has_connection = true;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !has_content_length {
        head.push_str(&format!("Content-Length: {}\r\n", response.body.len()));
    }
    if !has_connection {
        head.push_str("Connection: close\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&response.body)?;
    stream.flush()
}

/// 受控门控并发回环 HTTP 服务（用于验证 single-flight 请求合并与并发隔离）。
///
/// 匹配 `gated_path` 的首个请求在读完后发送到达信号并暂停响应，直到显式调用
/// [`Self::release_gated`] 或 [`Drop`]；其余请求按路径立即返回，不会阻塞。
pub struct GatedHttpServer {
    /// 唤醒监听的地址。
    wake_addr: SocketAddr,
    /// 停止信号。
    stop: Arc<AtomicBool>,
    /// 放行门闩。
    release: Arc<(Mutex<bool>, Condvar)>,
    /// 首个门控请求到达通知接收端。
    arrived_rx: Option<mpsc::Receiver<String>>,
    /// 后台监听线程。
    handle: Option<JoinHandle<()>>,
}

impl fmt::Debug for GatedHttpServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GatedHttpServer")
            .field("wake_addr", &self.wake_addr)
            .finish_non_exhaustive()
    }
}

impl GatedHttpServer {
    /// 启动受控门控服务。
    pub fn spawn(
        gated_path: &'static str,
        gated_body: &'static [u8],
        immediate_responses: Vec<(&'static str, &'static [u8])>,
    ) -> (String, Self) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("绑定门控 HTTP 测试服务端口");
        let local_addr = listener.local_addr().expect("读取门控 HTTP 服务地址");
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
            while !worker_stop.load(Ordering::Acquire) {
                let (mut stream, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(_) if worker_stop.load(Ordering::Acquire) => break,
                    Err(error) => panic!("接收门控 HTTP 请求失败: {error}"),
                };
                if worker_stop.load(Ordering::Acquire) {
                    break;
                }
                let req = match read_http_request(&mut stream) {
                    Ok(req) => req,
                    Err(_) if worker_stop.load(Ordering::Acquire) => break,
                    Err(_) => continue,
                };
                let path = req.path;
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
                        let _ = write_http_response(&mut stream, &HttpMockResponse::ok(gated_body));
                        let _ = stream.shutdown(Shutdown::Both);
                    }));
                } else {
                    let body = immediate_map
                        .iter()
                        .find_map(|&(expected_path, body)| (expected_path == path).then_some(body));
                    conn_handles.push(thread::spawn(move || {
                        let resp = match body {
                            Some(data) => HttpMockResponse::ok(data),
                            None => HttpMockResponse::status(404, b"unexpected path".to_vec()),
                        };
                        let _ = write_http_response(&mut stream, &resp);
                        let _ = stream.shutdown(Shutdown::Both);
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

    /// 等待被门控的首个请求到达服务端并完成请求解析。
    pub fn wait_gated_arrived(&mut self, timeout: Duration) -> String {
        self.arrived_rx
            .take()
            .expect("门控到达信号已被消费")
            .recv_timeout(timeout)
            .expect("等待门控请求到达超时")
    }

    /// 放行被暂停的首个请求。
    pub fn release_gated(&self) {
        let mut released = self
            .release
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *released = true;
        self.release.1.notify_all();
    }

    /// 放行、停止监听并等待全部服务端线程退出。
    pub fn finish(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        self.release_gated();
        if !self.stop.swap(true, Ordering::AcqRel) {
            let _ = TcpStream::connect_timeout(&self.wake_addr, Duration::from_millis(200));
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for GatedHttpServer {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}
