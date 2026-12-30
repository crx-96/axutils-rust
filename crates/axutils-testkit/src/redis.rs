//! 单机 RESP2 与多端口 Redis Cluster 离线协议替身。
//!
//! 完全使用纯标准库实现 RESP2 解析与编码，不反向依赖 `redis` crate；支持
//! `CLUSTER SLOTS`、`CLUSTER NODES`、`CLUSTER SHARDS`、`-MOVED`、`-ASK`/`ASKING`、
//! 可配置慢握手延迟以及连接与握手次数统计。

use std::{
    collections::HashMap,
    fmt,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// Redis Cluster 标准总槽位数（`0..=16383`）。
pub const CLUSTER_SLOT_COUNT: u16 = 16_384;

/// 并发连接计数器（跟踪累计、当前活跃与峰值活跃连接数）。
#[derive(Debug, Default)]
struct ConnectionMetrics {
    /// 累计已接受连接数。
    total: AtomicUsize,
    /// 当前活跃连接数。
    active: AtomicUsize,
    /// 历史峰值活跃连接数。
    peak: AtomicUsize,
    /// 已服务的 `CLUSTER SLOTS`/`CLUSTER NODES`/`CLUSTER SHARDS` 握手次数。
    handshakes: AtomicUsize,
}

impl ConnectionMetrics {
    /// 记录新连接建立并更新峰值高水位。
    fn on_open(&self) {
        self.total.fetch_add(1, Ordering::AcqRel);
        let active = self.active.fetch_add(1, Ordering::AcqRel) + 1;
        self.peak.fetch_max(active, Ordering::AcqRel);
    }

    /// 记录连接关闭。
    fn on_close(&self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 保证任意退出路径（含 panic）均能正确归还活跃连接计数。
struct ActiveGuard<'a>(&'a ConnectionMetrics);

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.on_close();
    }
}

/// 计算 Redis Cluster 键对应的哈希槽（CRC16-XMODEM，完整支持 `{hash_tag}` 语义）。
pub fn key_slot(key: &[u8]) -> u16 {
    let hashed = if let Some(start) = key.iter().position(|&b| b == b'{') {
        if let Some(rel_end) = key[start + 1..].iter().position(|&b| b == b'}') {
            if rel_end > 0 {
                &key[start + 1..start + 1 + rel_end]
            } else {
                key
            }
        } else {
            key
        }
    } else {
        key
    };
    crc16_xmodem(hashed) % CLUSTER_SLOT_COUNT
}

/// 标准 CRC16-XMODEM 校验实现（多项式 `0x1021`，初值 `0x0000`）。
fn crc16_xmodem(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &byte in bytes {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            if crc & 0x8000 != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// 将任意字节序列编码为 RESP2 Bulk String（`$len\r\n<bytes>\r\n`）。
pub fn encode_bulk(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 16);
    out.extend_from_slice(format!("${}\r\n", bytes.len()).as_bytes());
    out.extend_from_slice(bytes);
    out.extend_from_slice(b"\r\n");
    out
}

/// 读取一条 RESP2 命令（支持标准 `*N\r\n$len\r\n...` 数组与简单内联命令）。
fn read_resp_command(reader: &mut BufReader<TcpStream>) -> io::Result<Option<Vec<Vec<u8>>>> {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(error) => return Err(error),
    }
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Ok(Some(Vec::new()));
    }
    if let Some(count_str) = trimmed.strip_prefix('*') {
        let count: usize = count_str
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid RESP array length"))?;
        if count > 10_000 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "RESP array too large",
            ));
        }
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            let mut bulk_header = String::new();
            let n = reader.read_line(&mut bulk_header)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated RESP bulk header",
                ));
            }
            let len_str = bulk_header
                .trim_end_matches(['\r', '\n'])
                .strip_prefix('$')
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "expected RESP bulk string")
                })?;
            let len: usize = len_str.parse().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid RESP bulk length")
            })?;
            if len > 16 * 1024 * 1024 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "RESP bulk string too large",
                ));
            }
            let mut buf = vec![0u8; len];
            reader.read_exact(&mut buf)?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf)?;
            args.push(buf);
        }
        return Ok(Some(args));
    }
    // 兼容内联命令（如 `PING\r\n`）。
    Ok(Some(
        trimmed
            .split_ascii_whitespace()
            .map(|part| part.as_bytes().to_vec())
            .collect(),
    ))
}

/// 从字节命令提取大写命令名字符串。
fn command_name(command: &[Vec<u8>]) -> String {
    command
        .first()
        .map(|arg| String::from_utf8_lossy(arg).to_ascii_uppercase())
        .unwrap_or_default()
}

/// 估算带键命令的首个键参数位置（用于自动计算哈希槽）。
fn command_key<'a>(name: &str, command: &'a [Vec<u8>]) -> Option<&'a [u8]> {
    match name {
        "GET" | "SET" | "SETEX" | "PSETEX" | "SETNX" | "DEL" | "UNLINK" | "EXISTS" | "EXPIRE"
        | "PEXPIRE" | "TTL" | "PTTL" | "INCR" | "INCRBY" | "DECR" | "DECRBY" | "APPEND"
        | "STRLEN" | "HGET" | "HSET" | "HDEL" | "HGETALL" | "LPUSH" | "RPUSH" | "LPOP" | "RPOP"
        | "SADD" | "SREM" | "SMEMBERS" | "ZADD" | "ZREM" | "ZRANGE" | "MGET" => {
            command.get(1).map(Vec::as_slice)
        }
        // `EVAL script numkeys key1 ...`：当 `numkeys > 0` 时第 4 个参数为首个键。
        "EVAL" | "EVAL_RO" | "EVALSHA" | "EVALSHA_RO" => {
            let numkeys = command
                .get(2)
                .and_then(|v| std::str::from_utf8(v).ok())
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            if numkeys > 0 {
                command.get(3).map(Vec::as_slice)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// 原始 RESP2 命令回调类型（返回 `None` 关闭连接，返回空 `Vec` 表示不响应以模拟超时）。
type RawCommandHandler = Arc<dyn Fn(&[Vec<u8>]) -> Option<Vec<u8>> + Send + Sync + 'static>;

/// 仅绑定临时 loopback 端口的单机 RESP2 测试服务。
pub struct RespMockServer {
    /// 监听的回环地址。
    address: SocketAddr,
    /// 记录的命令名列表。
    commands: Arc<Mutex<Vec<String>>>,
    /// 记录的完整命令参数列表。
    full_commands: Arc<Mutex<Vec<Vec<String>>>>,
    /// 连接与握手统计。
    metrics: Arc<ConnectionMetrics>,
    /// 握手人工延迟（纳秒）。
    handshake_delay_ns: Arc<AtomicU64>,
    /// 停止信号。
    stop: Arc<AtomicBool>,
    /// 活跃 TCP 连接，便于 `Drop` 立即唤醒退出。
    active_streams: Arc<Mutex<Vec<TcpStream>>>,
    /// 监听线程句柄。
    worker: Option<JoinHandle<()>>,
}

impl fmt::Debug for RespMockServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RespMockServer")
            .field("address", &self.address)
            .field("connections", &self.connection_count())
            .field("handshakes", &self.handshake_count())
            .finish_non_exhaustive()
    }
}

impl RespMockServer {
    /// 使用 UTF-8 命令参数回调启动单机 RESP2 服务。
    ///
    /// 回调返回 `None` 立即关闭连接；返回空 `Vec` 则保持静默以模拟响应超时。
    pub fn start(reply: impl Fn(&[String]) -> Option<Vec<u8>> + Send + Sync + 'static) -> Self {
        Self::start_raw(move |raw| {
            let args: Vec<String> = raw
                .iter()
                .map(|part| String::from_utf8_lossy(part).into_owned())
                .collect();
            reply(&args)
        })
    }

    /// 使用返回静态字节切片的回调启动单机 RESP2 服务（兼容旧版 `RedisTestServer::start`）。
    pub fn start_static(
        reply: impl Fn(&[String]) -> Option<&'static [u8]> + Send + Sync + 'static,
    ) -> Self {
        Self::start(move |args| reply(args).map(|bytes| bytes.to_vec()))
    }

    /// 使用二进制安全原始参数回调启动单机 RESP2 服务。
    pub fn start_raw(
        reply: impl Fn(&[Vec<u8>]) -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("绑定 RESP 测试服务端口");
        let address = listener.local_addr().expect("读取 RESP 测试服务端口");
        let stop = Arc::new(AtomicBool::new(false));
        let commands = Arc::new(Mutex::new(Vec::new()));
        let full_commands = Arc::new(Mutex::new(Vec::new()));
        let metrics = Arc::new(ConnectionMetrics::default());
        let handshake_delay_ns = Arc::new(AtomicU64::new(0));
        let active_streams = Arc::new(Mutex::new(Vec::new()));
        let handler: RawCommandHandler = Arc::new(reply);

        let worker_stop = Arc::clone(&stop);
        let worker_commands = Arc::clone(&commands);
        let worker_full = Arc::clone(&full_commands);
        let worker_metrics = Arc::clone(&metrics);
        let worker_delay = Arc::clone(&handshake_delay_ns);
        let worker_streams = Arc::clone(&active_streams);
        let worker = thread::spawn(move || {
            let mut connections = Vec::new();
            while !worker_stop.load(Ordering::Acquire) {
                let (mut stream, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(_) if worker_stop.load(Ordering::Acquire) => break,
                    Err(error) => panic!("接收 RESP 测试连接失败: {error}"),
                };
                if worker_stop.load(Ordering::Acquire) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                if let Ok(clone) = stream.try_clone() {
                    worker_streams
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(clone);
                }
                let stop = Arc::clone(&worker_stop);
                let commands = Arc::clone(&worker_commands);
                let full = Arc::clone(&worker_full);
                let metrics = Arc::clone(&worker_metrics);
                let delay = Arc::clone(&worker_delay);
                let handler = Arc::clone(&handler);
                connections.push(thread::spawn(move || {
                    metrics.on_open();
                    let _active = ActiveGuard(&metrics);
                    let Ok(reader_stream) = stream.try_clone() else {
                        return;
                    };
                    let mut reader = BufReader::new(reader_stream);
                    while !stop.load(Ordering::Acquire) {
                        let command = match read_resp_command(&mut reader) {
                            Ok(Some(cmd)) if cmd.is_empty() => continue,
                            Ok(Some(cmd)) => cmd,
                            Ok(None) => break,
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                                ) =>
                            {
                                continue;
                            }
                            Err(_) => break,
                        };
                        let name = command_name(&command);
                        commands
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(name.clone());
                        full.lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(
                                command
                                    .iter()
                                    .map(|part| String::from_utf8_lossy(part).into_owned())
                                    .collect(),
                            );
                        if name == "CLUSTER"
                            && command
                                .get(1)
                                .is_some_and(|s| s.eq_ignore_ascii_case(b"SLOTS"))
                        {
                            metrics.handshakes.fetch_add(1, Ordering::AcqRel);
                            let wait = delay.load(Ordering::Acquire);
                            if wait > 0 {
                                thread::sleep(Duration::from_nanos(wait));
                            }
                            let slots = format!(
                                "*1\r\n*3\r\n:0\r\n:16383\r\n*2\r\n$9\r\n127.0.0.1\r\n:{}\r\n",
                                address.port()
                            );
                            if stream.write_all(slots.as_bytes()).is_err() {
                                break;
                            }
                            continue;
                        }
                        let Some(response) = handler(&command) else {
                            let _ = stream.shutdown(Shutdown::Both);
                            break;
                        };
                        if !response.is_empty() && stream.write_all(&response).is_err() {
                            break;
                        }
                    }
                    let _ = stream.shutdown(Shutdown::Both);
                }));
            }
            for connection in connections {
                let _ = connection.join();
            }
        });

        Self {
            address,
            commands,
            full_commands,
            metrics,
            handshake_delay_ns,
            stop,
            active_streams,
            worker: Some(worker),
        }
    }

    /// 配置 `CLUSTER SLOTS` 握手响应延迟。
    pub fn set_handshake_delay(&self, delay: Duration) {
        self.handshake_delay_ns
            .store(delay.as_nanos() as u64, Ordering::Release);
    }

    /// 返回监听地址。
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// 返回 `redis://127.0.0.1:<port>` 连接 URL。
    pub fn url(&self) -> String {
        format!("redis://{}", self.address)
    }

    /// 返回已接收命令的大写命令名序列快照。
    pub fn commands(&self) -> Vec<String> {
        self.commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 返回已接收命令的完整参数列表快照。
    pub fn full_commands(&self) -> Vec<Vec<String>> {
        self.full_commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 返回累计已建立连接数。
    pub fn connection_count(&self) -> usize {
        self.metrics.total.load(Ordering::Acquire)
    }

    /// 返回当前活跃连接数。
    pub fn active_connections(&self) -> usize {
        self.metrics.active.load(Ordering::Acquire)
    }

    /// 返回历史峰值活跃连接数。
    pub fn peak_active_connections(&self) -> usize {
        self.metrics.peak.load(Ordering::Acquire)
    }

    /// 返回已服务的集群握手次数。
    pub fn handshake_count(&self) -> usize {
        self.metrics.handshakes.load(Ordering::Acquire)
    }
}

impl Drop for RespMockServer {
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

/// 单个 Cluster 节点的静态拓扑元数据。
#[derive(Debug, Clone)]
struct ClusterSlotRange {
    /// 节点 40 位十六进制 ID。
    node_id: String,
    /// 节点监听地址。
    address: SocketAddr,
    /// 负责的起始槽位（含）。
    start: u16,
    /// 负责的结束槽位（含）。
    end: u16,
}

/// Cluster 自定义命令回调类型，参数为 `(node_index, command_args)`。
type ClusterCommandHandler = Arc<dyn Fn(usize, &[Vec<u8>]) -> Option<Vec<u8>> + Send + Sync>;

/// Cluster 共享可变状态（KV 存储、重定向规则与命令记录）。
struct ClusterSharedState {
    /// 内存 KV 存储（当无自定义回调覆盖时使用）。
    store: Mutex<HashMap<Vec<u8>, Vec<u8>>>,
    /// 强制注入的 `-MOVED` 槽位重定向表（`slot -> target_node_index`）。
    moved_overrides: Mutex<HashMap<u16, usize>>,
    /// 强制注入的 `-ASK` 槽位迁移表（`slot -> target_node_index`）。
    ask_overrides: Mutex<HashMap<u16, usize>>,
    /// 各节点记录的完整命令列表。
    node_commands: Vec<Mutex<Vec<Vec<String>>>>,
    /// 握手人工延迟（纳秒）。
    handshake_delay_ns: AtomicU64,
    /// 全局连接与握手统计。
    metrics: ConnectionMetrics,
    /// 可选自定义命令处理器（返回 `Some(resp)` 覆盖默认行为，`None` 走默认处理）。
    custom_handler: Option<ClusterCommandHandler>,
}

/// [`RespClusterMock`] 构建器。
pub struct RespClusterMockBuilder {
    /// 集群主节点数（默认 3）。
    node_count: usize,
    /// 握手延迟（默认 0）。
    handshake_delay: Duration,
    /// 可选自定义命令回调。
    custom_handler: Option<ClusterCommandHandler>,
}

impl fmt::Debug for RespClusterMockBuilder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RespClusterMockBuilder")
            .field("node_count", &self.node_count)
            .field("handshake_delay", &self.handshake_delay)
            .finish_non_exhaustive()
    }
}

impl Default for RespClusterMockBuilder {
    fn default() -> Self {
        Self {
            node_count: 3,
            handshake_delay: Duration::ZERO,
            custom_handler: None,
        }
    }
}

impl RespClusterMockBuilder {
    /// 设置集群主节点数量（至少 1 个）。
    pub fn nodes(mut self, count: usize) -> Self {
        self.node_count = count.max(1);
        self
    }

    /// 设置每次 `CLUSTER SLOTS`/`CLUSTER NODES`/`CLUSTER SHARDS` 握手的延迟。
    pub fn handshake_delay(mut self, delay: Duration) -> Self {
        self.handshake_delay = delay;
        self
    }

    /// 注册自定义命令回调；参数为 `(node_index, command_args)`，返回 `None` 时回退到内置实现。
    pub fn handler(
        mut self,
        handler: impl Fn(usize, &[Vec<u8>]) -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        self.custom_handler = Some(Arc::new(handler));
        self
    }

    /// 绑定临时回环端口并启动多端口 Redis Cluster 替身。
    pub fn build(self) -> RespClusterMock {
        let count = self.node_count;
        let mut listeners = Vec::with_capacity(count);
        let mut addresses = Vec::with_capacity(count);
        for _ in 0..count {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("绑定 Cluster 测试节点端口");
            let addr = listener.local_addr().expect("读取 Cluster 测试节点端口");
            listeners.push(listener);
            addresses.push(addr);
        }

        // 将 0..=16383 均匀切分给各节点。
        let mut topology = Vec::with_capacity(count);
        let base = CLUSTER_SLOT_COUNT as usize / count;
        let rem = CLUSTER_SLOT_COUNT as usize % count;
        let mut cursor = 0usize;
        for (idx, addr) in addresses.iter().enumerate() {
            let width = base + usize::from(idx < rem);
            let start = cursor as u16;
            let end = (cursor + width - 1) as u16;
            cursor += width;
            topology.push(ClusterSlotRange {
                node_id: format!("{idx:040x}"),
                address: *addr,
                start,
                end,
            });
        }

        let topology = Arc::new(topology);
        let node_commands = (0..count).map(|_| Mutex::new(Vec::new())).collect();
        let state = Arc::new(ClusterSharedState {
            store: Mutex::new(HashMap::new()),
            moved_overrides: Mutex::new(HashMap::new()),
            ask_overrides: Mutex::new(HashMap::new()),
            node_commands,
            handshake_delay_ns: AtomicU64::new(self.handshake_delay.as_nanos() as u64),
            metrics: ConnectionMetrics::default(),
            custom_handler: self.custom_handler,
        });
        let stop = Arc::new(AtomicBool::new(false));
        let active_streams = Arc::new(Mutex::new(Vec::new()));
        let mut workers = Vec::with_capacity(count);

        for (node_idx, listener) in listeners.into_iter().enumerate() {
            let stop = Arc::clone(&stop);
            let state = Arc::clone(&state);
            let topology = Arc::clone(&topology);
            let active_streams = Arc::clone(&active_streams);
            workers.push(thread::spawn(move || {
                let mut conn_handles = Vec::new();
                while !stop.load(Ordering::Acquire) {
                    let (mut stream, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(_) if stop.load(Ordering::Acquire) => break,
                        Err(error) => panic!("接收 Cluster 节点连接失败: {error}"),
                    };
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    if let Ok(clone) = stream.try_clone() {
                        active_streams
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(clone);
                    }
                    let stop = Arc::clone(&stop);
                    let state = Arc::clone(&state);
                    let topology = Arc::clone(&topology);
                    conn_handles.push(thread::spawn(move || {
                        serve_cluster_connection(node_idx, &mut stream, &state, &topology, &stop);
                        let _ = stream.shutdown(Shutdown::Both);
                    }));
                }
                for handle in conn_handles {
                    let _ = handle.join();
                }
            }));
        }

        RespClusterMock {
            topology,
            state,
            stop,
            active_streams,
            workers,
        }
    }
}

/// 多端口离线 Redis Cluster 协议替身。
pub struct RespClusterMock {
    /// 节点拓扑表。
    topology: Arc<Vec<ClusterSlotRange>>,
    /// 共享状态与统计。
    state: Arc<ClusterSharedState>,
    /// 停止信号。
    stop: Arc<AtomicBool>,
    /// 活跃连接句柄。
    active_streams: Arc<Mutex<Vec<TcpStream>>>,
    /// 各节点监听线程。
    workers: Vec<JoinHandle<()>>,
}

impl fmt::Debug for RespClusterMock {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RespClusterMock")
            .field("nodes", &self.topology.len())
            .field("total_connections", &self.total_connections())
            .field("handshakes", &self.handshake_count())
            .finish_non_exhaustive()
    }
}

impl RespClusterMock {
    /// 使用指定节点数快速启动默认 Cluster 替身。
    pub fn start(node_count: usize) -> Self {
        Self::builder().nodes(node_count).build()
    }

    /// 创建 Cluster 替身构建器。
    pub fn builder() -> RespClusterMockBuilder {
        RespClusterMockBuilder::default()
    }

    /// 返回全部节点监听地址。
    pub fn node_addresses(&self) -> Vec<SocketAddr> {
        self.topology.iter().map(|node| node.address).collect()
    }

    /// 返回全部节点的 `redis://127.0.0.1:<port>` URL。
    pub fn node_urls(&self) -> Vec<String> {
        self.topology
            .iter()
            .map(|node| format!("redis://{}", node.address))
            .collect()
    }

    /// 返回指定节点负责的槽位区间 `[start, end]`（含端点）。
    pub fn node_slot_range(&self, node_idx: usize) -> (u16, u16) {
        let node = &self.topology[node_idx];
        (node.start, node.end)
    }

    /// 返回指定键在当前拓扑下的归属节点下标。
    pub fn owner_of_key(&self, key: &[u8]) -> usize {
        let slot = key_slot(key);
        self.topology
            .iter()
            .position(|node| slot >= node.start && slot <= node.end)
            .unwrap_or(0)
    }

    /// 动态注入或移除 `-MOVED <slot> <host>:<port>` 重定向规则。
    pub fn set_moved_redirect(&self, slot: u16, target_node_idx: Option<usize>) {
        let mut map = self
            .state
            .moved_overrides
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match target_node_idx {
            Some(idx) => {
                assert!(idx < self.topology.len(), "目标节点下标越界");
                map.insert(slot, idx);
            }
            None => {
                map.remove(&slot);
            }
        }
    }

    /// 动态注入或移除 `-ASK <slot> <host>:<port>` 迁移重定向规则。
    pub fn set_ask_redirect(&self, slot: u16, target_node_idx: Option<usize>) {
        let mut map = self
            .state
            .ask_overrides
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match target_node_idx {
            Some(idx) => {
                assert!(idx < self.topology.len(), "目标节点下标越界");
                map.insert(slot, idx);
            }
            None => {
                map.remove(&slot);
            }
        }
    }

    /// 动态更新握手延迟。
    pub fn set_handshake_delay(&self, delay: Duration) {
        self.state
            .handshake_delay_ns
            .store(delay.as_nanos() as u64, Ordering::Release);
    }

    /// 返回指定节点接收到的完整命令列表快照。
    pub fn node_commands(&self, node_idx: usize) -> Vec<Vec<String>> {
        self.state.node_commands[node_idx]
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 返回集群累计接收的连接数。
    pub fn total_connections(&self) -> usize {
        self.state.metrics.total.load(Ordering::Acquire)
    }

    /// 返回集群当前活跃连接数。
    pub fn active_connections(&self) -> usize {
        self.state.metrics.active.load(Ordering::Acquire)
    }

    /// 返回集群历史峰值活跃连接数。
    pub fn peak_active_connections(&self) -> usize {
        self.state.metrics.peak.load(Ordering::Acquire)
    }

    /// 返回集群累计服务的拓扑握手次数。
    pub fn handshake_count(&self) -> usize {
        self.state.metrics.handshakes.load(Ordering::Acquire)
    }
}

impl Drop for RespClusterMock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(streams) = self.active_streams.lock() {
            for stream in streams.iter() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        for node in self.topology.iter() {
            let _ = TcpStream::connect_timeout(&node.address, Duration::from_millis(200));
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

/// 服务单个 Cluster 节点连接（维护每连接 `ASKING` 状态）。
fn serve_cluster_connection(
    node_idx: usize,
    stream: &mut TcpStream,
    state: &ClusterSharedState,
    topology: &[ClusterSlotRange],
    stop: &AtomicBool,
) {
    state.metrics.on_open();
    let _active = ActiveGuard(&state.metrics);
    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_stream);
    let mut asking = false;

    while !stop.load(Ordering::Acquire) {
        let command = match read_resp_command(&mut reader) {
            Ok(Some(cmd)) if cmd.is_empty() => continue,
            Ok(Some(cmd)) => cmd,
            Ok(None) => break,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(_) => break,
        };
        let name = command_name(&command);
        state.node_commands[node_idx]
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(
                command
                    .iter()
                    .map(|part| String::from_utf8_lossy(part).into_owned())
                    .collect(),
            );

        // `ASKING` 仅对紧随其后的下一条命令生效。
        if name == "ASKING" {
            asking = true;
            if stream.write_all(b"+OK\r\n").is_err() {
                break;
            }
            continue;
        }
        let had_asking = std::mem::take(&mut asking);

        if name == "HELLO" {
            if stream
                .write_all(b"-ERR unknown command 'HELLO'\r\n")
                .is_err()
            {
                break;
            }
            continue;
        }

        if name == "CLUSTER" {
            let sub = command
                .get(1)
                .map(|s| String::from_utf8_lossy(s).to_ascii_uppercase())
                .unwrap_or_default();
            let resp = match sub.as_str() {
                "SLOTS" => {
                    on_cluster_handshake(state);
                    encode_cluster_slots(topology)
                }
                "NODES" => {
                    on_cluster_handshake(state);
                    encode_cluster_nodes(topology, node_idx)
                }
                "SHARDS" => {
                    on_cluster_handshake(state);
                    encode_cluster_shards(topology)
                }
                _ => b"-ERR unknown CLUSTER subcommand\r\n".to_vec(),
            };
            if stream.write_all(&resp).is_err() {
                break;
            }
            continue;
        }

        // 检查 `-ASK` 与 `-MOVED` 重定向。
        if let Some(key) = command_key(&name, &command) {
            let slot = key_slot(key);
            if !had_asking
                && let Some(target_idx) = state
                    .ask_overrides
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(&slot)
                    .copied()
            {
                let target = topology[target_idx].address;
                let msg = format!("-ASK {slot} {target}\r\n");
                if stream.write_all(msg.as_bytes()).is_err() {
                    break;
                }
                continue;
            }
            if !had_asking {
                let moved_target = state
                    .moved_overrides
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(&slot)
                    .copied();
                let owner_idx = moved_target.unwrap_or_else(|| {
                    topology
                        .iter()
                        .position(|node| slot >= node.start && slot <= node.end)
                        .unwrap_or(node_idx)
                });
                if owner_idx != node_idx {
                    let target = topology[owner_idx].address;
                    let msg = format!("-MOVED {slot} {target}\r\n");
                    if stream.write_all(msg.as_bytes()).is_err() {
                        break;
                    }
                    continue;
                }
            }
        }

        if let Some(handler) = &state.custom_handler
            && let Some(custom_resp) = handler(node_idx, &command)
        {
            if !custom_resp.is_empty() && stream.write_all(&custom_resp).is_err() {
                break;
            }
            continue;
        }

        let resp = handle_default_cluster_command(&name, &command, state);
        if name == "QUIT" {
            let _ = stream.write_all(&resp);
            break;
        }
        if stream.write_all(&resp).is_err() {
            break;
        }
    }
}

/// 累计握手次数并按配置执行握手延迟。
fn on_cluster_handshake(state: &ClusterSharedState) {
    state.metrics.handshakes.fetch_add(1, Ordering::AcqRel);
    let wait = state.handshake_delay_ns.load(Ordering::Acquire);
    if wait > 0 {
        thread::sleep(Duration::from_nanos(wait));
    }
}

/// 编码 `CLUSTER SLOTS` RESP2 响应。
fn encode_cluster_slots(topology: &[ClusterSlotRange]) -> Vec<u8> {
    let mut out = format!("*{}\r\n", topology.len()).into_bytes();
    for node in topology {
        let port = node.address.port();
        let entry = format!(
            "*3\r\n:{}\r\n:{}\r\n*2\r\n$9\r\n127.0.0.1\r\n:{port}\r\n",
            node.start, node.end
        );
        out.extend_from_slice(entry.as_bytes());
    }
    out
}

/// 编码 `CLUSTER NODES` RESP2 Bulk String 响应。
fn encode_cluster_nodes(topology: &[ClusterSlotRange], self_idx: usize) -> Vec<u8> {
    let mut text = String::new();
    for (idx, node) in topology.iter().enumerate() {
        let flags = if idx == self_idx {
            "myself,master"
        } else {
            "master"
        };
        let port = node.address.port();
        let bus_port = port.saturating_add(10_000);
        text.push_str(&format!(
            "{} 127.0.0.1:{port}@{bus_port} {flags} - 0 0 {} connected {}-{}\n",
            node.node_id,
            idx + 1,
            node.start,
            node.end
        ));
    }
    encode_bulk(text.as_bytes())
}

/// 编码 `CLUSTER SHARDS` RESP2 响应。
fn encode_cluster_shards(topology: &[ClusterSlotRange]) -> Vec<u8> {
    let mut out = format!("*{}\r\n", topology.len()).into_bytes();
    for node in topology {
        let port = node.address.port();
        let shard = format!(
            "*4\r\n$5\r\nslots\r\n*2\r\n:{}\r\n:{}\r\n$5\r\nnodes\r\n*1\r\n*6\r\n$2\r\nid\r\n${}\r\n{}\r\n$4\r\nport\r\n:{port}\r\n$2\r\nip\r\n$9\r\n127.0.0.1\r\n",
            node.start,
            node.end,
            node.node_id.len(),
            node.node_id,
        );
        out.extend_from_slice(shard.as_bytes());
    }
    out
}

/// 处理默认的集群内存 KV 与控制命令。
fn handle_default_cluster_command(
    name: &str,
    command: &[Vec<u8>],
    state: &ClusterSharedState,
) -> Vec<u8> {
    match name {
        "PING" => match command.get(1) {
            Some(msg) => encode_bulk(msg),
            None => b"+PONG\r\n".to_vec(),
        },
        "ECHO" => command
            .get(1)
            .map(|msg| encode_bulk(msg))
            .unwrap_or_else(|| b"-ERR wrong number of arguments\r\n".to_vec()),
        "READONLY" | "READWRITE" | "CLIENT" | "QUIT" => b"+OK\r\n".to_vec(),
        "GET" => {
            let Some(key) = command.get(1) else {
                return b"-ERR wrong number of arguments\r\n".to_vec();
            };
            let store = state
                .store
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match store.get(key) {
                Some(val) => encode_bulk(val),
                None => b"$-1\r\n".to_vec(),
            }
        }
        "SET" => {
            let (Some(key), Some(val)) = (command.get(1), command.get(2)) else {
                return b"-ERR wrong number of arguments\r\n".to_vec();
            };
            state
                .store
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(key.clone(), val.clone());
            b"+OK\r\n".to_vec()
        }
        "DEL" => {
            let mut store = state
                .store
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut deleted = 0usize;
            for key in command.iter().skip(1) {
                if store.remove(key).is_some() {
                    deleted += 1;
                }
            }
            format!(":{deleted}\r\n").into_bytes()
        }
        "EXISTS" => {
            let store = state
                .store
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let count = command
                .iter()
                .skip(1)
                .filter(|key| store.contains_key(*key))
                .count();
            format!(":{count}\r\n").into_bytes()
        }
        _ => format!("-ERR unknown command '{name}'\r\n").into_bytes(),
    }
}
