//! 轻量离线 SQL TCP wire 协议桩（PostgreSQL `ErrorResponse` 与 MySQL `ERR_Packet`）。
//!
//! 供 `axutils-sql` 在无 Docker 环境下实测 5 字节 `SQLSTATE` 解析、冲突分类与脱敏路径。

use std::{
    fmt,
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// 离线 SQL 协议桩的行为模式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlWireMode {
    /// 在 PostgreSQL 启动阶段直接返回携带指定 `SQLSTATE` 的 `ErrorResponse`（`'E'`）帧。
    PostgresStartupError {
        /// 5 字节 ASCII `SQLSTATE` 错误码（例如 `*b"23505"`）。
        sqlstate: [u8; 5],
        /// 错误描述文本（测试占位消息）。
        message: String,
    },
    /// 完成 PostgreSQL 无密码认证握手后，在后续查询消息上返回指定 `ErrorResponse`。
    PostgresQueryError {
        /// 5 字节 ASCII `SQLSTATE` 错误码（例如 `*b"40001"` / `*b"40P01"`）。
        sqlstate: [u8; 5],
        /// 错误描述文本（测试占位消息）。
        message: String,
    },
    /// 在 MySQL 初始握手阶段直接返回携带 `#` + 5 字节 `SQLSTATE` 的 `ERR_Packet` 帧。
    MysqlHandshakeError {
        /// MySQL 16 位数字错误码（例如 `1062` / `1213`）。
        error_code: u16,
        /// 5 字节 ASCII `SQLSTATE` 错误码（例如 `*b"23000"` / `*b"40001"`）。
        sqlstate: [u8; 5],
        /// 错误描述文本（测试占位消息）。
        message: String,
    },
}

/// 编码一帧 PostgreSQL `ErrorResponse`（消息类型 `'E'`）字节序列。
///
/// 帧格式遵循 PostgreSQL v3 协议：类型字节 `'E'` + 4 字节大端长度（含自身不含类型字节）
/// + 字段 `S`/`V`/`C`/`M` + 结尾 `\0`。
pub fn encode_postgres_error_frame(sqlstate: [u8; 5], message: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(32 + message.len());
    payload.push(b'S');
    payload.extend_from_slice(b"ERROR\0");
    payload.push(b'V');
    payload.extend_from_slice(b"ERROR\0");
    payload.push(b'C');
    payload.extend_from_slice(&sqlstate);
    payload.push(0);
    payload.push(b'M');
    payload.extend_from_slice(message.as_bytes());
    payload.push(0);
    payload.push(0);

    let len = (4 + payload.len()) as u32;
    let mut frame = Vec::with_capacity(1 + 4 + payload.len());
    frame.push(b'E');
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(&payload);
    frame
}

/// 编码一帧 MySQL `ERR_Packet`（含 `#` + 5 字节 ASCII `SQLSTATE`）。
///
/// 帧头为 3 字节小端负载长度 + 1 字节 `sequence_id`，负载首字节固定为 `0xFF`。
pub fn encode_mysql_err_packet(
    error_code: u16,
    sqlstate: [u8; 5],
    message: &str,
    sequence_id: u8,
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(9 + message.len());
    payload.push(0xFF);
    payload.extend_from_slice(&error_code.to_le_bytes());
    payload.push(b'#');
    payload.extend_from_slice(&sqlstate);
    payload.extend_from_slice(message.as_bytes());

    let len = payload.len();
    let mut frame = Vec::with_capacity(4 + len);
    frame.push((len & 0xFF) as u8);
    frame.push(((len >> 8) & 0xFF) as u8);
    frame.push(((len >> 16) & 0xFF) as u8);
    frame.push(sequence_id);
    frame.extend_from_slice(&payload);
    frame
}

/// PostgreSQL `AuthenticationOk` + `ReadyForQuery('I')` 最小握手完成帧。
const PG_AUTH_OK_AND_READY: [u8; 15] = [
    b'R', 0, 0, 0, 8, 0, 0, 0, 0, // AuthenticationOk
    b'Z', 0, 0, 0, 5, b'I', // ReadyForQuery(Idle)
];

/// PostgreSQL `ReadyForQuery('I')` 帧。
const PG_READY_FOR_QUERY: [u8; 6] = [b'Z', 0, 0, 0, 5, b'I'];

/// 轻量离线 SQL TCP wire 协议桩。
pub struct SqlWireStub {
    /// 监听的回环地址。
    address: SocketAddr,
    /// 停止信号。
    stop: Arc<AtomicBool>,
    /// 累计接收的 TCP 连接数。
    connections: Arc<AtomicUsize>,
    /// 活跃连接句柄，便于 `Drop` 时快速中断阻塞读取。
    active_streams: Arc<Mutex<Vec<TcpStream>>>,
    /// 后台监听线程。
    worker: Option<JoinHandle<()>>,
}

impl fmt::Debug for SqlWireStub {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SqlWireStub")
            .field("address", &self.address)
            .field("connections", &self.connections.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl SqlWireStub {
    /// 按指定协议模式启动回环 SQL wire 协议桩。
    pub fn start(mode: SqlWireMode) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("绑定 SQL 测试桩端口");
        let address = listener.local_addr().expect("读取 SQL 测试桩端口");
        let stop = Arc::new(AtomicBool::new(false));
        let connections = Arc::new(AtomicUsize::new(0));
        let active_streams = Arc::new(Mutex::new(Vec::new()));
        let mode = Arc::new(mode);

        let worker_stop = Arc::clone(&stop);
        let worker_conns = Arc::clone(&connections);
        let worker_streams = Arc::clone(&active_streams);
        let worker = thread::spawn(move || {
            let mut handles = Vec::new();
            while !worker_stop.load(Ordering::Acquire) {
                let (mut stream, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(_) if worker_stop.load(Ordering::Acquire) => break,
                    Err(error) => panic!("接收 SQL 测试桩连接失败: {error}"),
                };
                if worker_stop.load(Ordering::Acquire) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                if let Ok(clone) = stream.try_clone() {
                    worker_streams
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(clone);
                }
                worker_conns.fetch_add(1, Ordering::AcqRel);
                let mode = Arc::clone(&mode);
                let stop = Arc::clone(&worker_stop);
                handles.push(thread::spawn(move || {
                    let _ = handle_connection(&mut stream, &mode, &stop);
                    let _ = stream.shutdown(Shutdown::Both);
                }));
            }
            for handle in handles {
                let _ = handle.join();
            }
        });

        Self {
            address,
            stop,
            connections,
            active_streams,
            worker: Some(worker),
        }
    }

    /// 快捷启动：在 PostgreSQL 启动阶段返回指定 5 字节 `SQLSTATE`。
    pub fn start_postgres_error(sqlstate: [u8; 5], message: impl Into<String>) -> Self {
        Self::start(SqlWireMode::PostgresStartupError {
            sqlstate,
            message: message.into(),
        })
    }

    /// 快捷启动：PostgreSQL 握手成功后，在任意查询消息上返回指定 `SQLSTATE`。
    pub fn start_postgres_query_error(sqlstate: [u8; 5], message: impl Into<String>) -> Self {
        Self::start(SqlWireMode::PostgresQueryError {
            sqlstate,
            message: message.into(),
        })
    }

    /// 快捷启动：在 MySQL 初始握手阶段返回指定错误码与 5 字节 `SQLSTATE`。
    pub fn start_mysql_error(
        error_code: u16,
        sqlstate: [u8; 5],
        message: impl Into<String>,
    ) -> Self {
        Self::start(SqlWireMode::MysqlHandshakeError {
            error_code,
            sqlstate,
            message: message.into(),
        })
    }

    /// 返回监听地址。
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// 返回监听端口。
    pub fn port(&self) -> u16 {
        self.address.port()
    }

    /// 返回累计接收的 TCP 连接数。
    pub fn connection_count(&self) -> usize {
        self.connections.load(Ordering::Acquire)
    }

    /// 返回指向当前桩的占位 PostgreSQL 连接 URL（禁用 TLS）。
    pub fn postgres_url(&self) -> String {
        format!(
            "postgres://stub:stub@127.0.0.1:{}/stub?sslmode=disable",
            self.address.port()
        )
    }

    /// 返回指向当前桩的占位 MySQL 连接 URL（禁用 TLS）。
    pub fn mysql_url(&self) -> String {
        format!(
            "mysql://stub:stub@127.0.0.1:{}/stub?ssl-mode=disabled",
            self.address.port()
        )
    }
}

impl Drop for SqlWireStub {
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

/// 读取 PostgreSQL 启动消息；若客户端先发送 `SSLRequest` 则回 `'N'` 后继续读取真实启动包。
fn read_pg_startup(stream: &mut TcpStream) -> io::Result<()> {
    for _ in 0..2 {
        let mut header = [0u8; 8];
        stream.read_exact(&mut header)?;
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let code = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        // `80877103` 为 PostgreSQL SSLRequest 魔数。
        if len == 8 && code == 80_877_103 {
            stream.write_all(b"N")?;
            stream.flush()?;
            continue;
        }
        let remaining = len.saturating_sub(8);
        if remaining > 64 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "startup packet too large",
            ));
        }
        let mut body = vec![0u8; remaining];
        stream.read_exact(&mut body)?;
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "unexpected repeated SSLRequest",
    ))
}

/// 处理单个 SQL 客户端连接。
fn handle_connection(
    stream: &mut TcpStream,
    mode: &SqlWireMode,
    stop: &AtomicBool,
) -> io::Result<()> {
    match mode {
        SqlWireMode::PostgresStartupError { sqlstate, message } => {
            read_pg_startup(stream)?;
            let frame = encode_postgres_error_frame(*sqlstate, message);
            stream.write_all(&frame)?;
            stream.flush()
        }
        SqlWireMode::PostgresQueryError { sqlstate, message } => {
            read_pg_startup(stream)?;
            stream.write_all(&PG_AUTH_OK_AND_READY)?;
            stream.flush()?;
            let err_frame = encode_postgres_error_frame(*sqlstate, message);
            while !stop.load(Ordering::Acquire) {
                let mut msg_header = [0u8; 5];
                if stream.read_exact(&mut msg_header).is_err() {
                    break;
                }
                let msg_type = msg_header[0];
                let len = u32::from_be_bytes([
                    msg_header[1],
                    msg_header[2],
                    msg_header[3],
                    msg_header[4],
                ]) as usize;
                let remaining = len.saturating_sub(4);
                if remaining > 1024 * 1024 {
                    break;
                }
                let mut payload = vec![0u8; remaining];
                stream.read_exact(&mut payload)?;
                if msg_type == b'X' {
                    break;
                }
                // 仅在简单查询 `'Q'` 或扩展查询触发 `'S'`/`'E'` 时返回错误与就绪帧。
                if matches!(msg_type, b'Q' | b'S' | b'E') {
                    stream.write_all(&err_frame)?;
                    stream.write_all(&PG_READY_FOR_QUERY)?;
                    stream.flush()?;
                }
            }
            Ok(())
        }
        SqlWireMode::MysqlHandshakeError {
            error_code,
            sqlstate,
            message,
        } => {
            let frame = encode_mysql_err_packet(*error_code, *sqlstate, message, 0);
            stream.write_all(&frame)?;
            stream.flush()
        }
    }
}
