//! 离线 SMTP 协议替身（明文 / STARTTLS / 隐式 TLS、认证校验、收件记录与并发峰值统计）。

use std::{
    fmt,
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use rustls::{ServerConfig, ServerConnection, StreamOwned};

use crate::tls;

/// SMTP 连接安全模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SmtpSecurityMode {
    /// 纯明文 SMTP（无 TLS）。
    #[default]
    Plain,
    /// 明文问候后支持 `STARTTLS` 升级到回环 TLS。
    StartTls,
    /// 建连即完成隐式回环 TLS 握手。
    ImplicitTls,
}

/// 建连后的问候行为模式，用于模拟握手超时与立即断连。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SmtpGreetingMode {
    /// 正常发送 `220 localhost ready\r\n`。
    #[default]
    Normal,
    /// 接受 TCP 连接后保持静默，触发客户端读取超时。
    Silent,
    /// 接受 TCP 连接后立即断开。
    CloseImmediately,
}

/// 服务端记录的一封已接收邮件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedEmail {
    /// `MAIL FROM` 原始参数。
    pub mail_from: String,
    /// `RCPT TO` 参数列表。
    pub rcpt_to: Vec<String>,
    /// `DATA` 正文内容（已去掉末尾 `.\r\n`）。
    pub data: String,
}

/// [`SmtpMockServer`] 配置构建器。
#[derive(Debug, Clone)]
pub struct SmtpMockConfig {
    /// 传输安全模式。
    security: SmtpSecurityMode,
    /// 问候行为。
    greeting_mode: SmtpGreetingMode,
    /// 预期用户名与密码（`Some` 时强制校验 `AUTH PLAIN` / `AUTH LOGIN`）。
    expected_auth: Option<(String, String)>,
    /// 最终 `DATA` 响应行。
    data_reply: Vec<u8>,
    /// 自定义 `MAIL FROM` 响应行（`None` 返回 `250 ok`）。
    mail_from_reply: Option<Vec<u8>>,
    /// 自定义 `RCPT TO` 响应行（`None` 返回 `250 ok`）。
    rcpt_to_reply: Option<Vec<u8>>,
    /// `DATA` 结束后的响应延迟（用于压测并发连接池上限）。
    data_delay: Duration,
    /// 收到 `DATA` 终止符后是否直接关闭连接（不发最终响应）。
    drop_after_data: bool,
}

impl Default for SmtpMockConfig {
    fn default() -> Self {
        Self {
            security: SmtpSecurityMode::Plain,
            greeting_mode: SmtpGreetingMode::Normal,
            expected_auth: None,
            data_reply: b"250 2.0.0 accepted\r\n".to_vec(),
            mail_from_reply: None,
            rcpt_to_reply: None,
            data_delay: Duration::ZERO,
            drop_after_data: false,
        }
    }
}

impl SmtpMockConfig {
    /// 设置连接安全模式。
    pub fn security(mut self, mode: SmtpSecurityMode) -> Self {
        self.security = mode;
        self
    }

    /// 设置建连问候行为。
    pub fn greeting_mode(mut self, mode: SmtpGreetingMode) -> Self {
        self.greeting_mode = mode;
        self
    }

    /// 设置预期 SMTP 认证凭据。
    pub fn expected_auth(mut self, user: impl Into<String>, password: impl Into<String>) -> Self {
        self.expected_auth = Some((user.into(), password.into()));
        self
    }

    /// 自定义 `DATA` 结束后的响应行（须以 `\r\n` 结尾）。
    pub fn data_reply(mut self, reply: impl Into<Vec<u8>>) -> Self {
        self.data_reply = reply.into();
        self
    }

    /// 自定义 `MAIL FROM` 响应行（须以 `\r\n` 结尾）。
    pub fn mail_from_reply(mut self, reply: impl Into<Vec<u8>>) -> Self {
        self.mail_from_reply = Some(reply.into());
        self
    }

    /// 自定义 `RCPT TO` 响应行（须以 `\r\n` 结尾）。
    pub fn rcpt_to_reply(mut self, reply: impl Into<Vec<u8>>) -> Self {
        self.rcpt_to_reply = Some(reply.into());
        self
    }

    /// 设置发送 `DATA` 最终响应前的延迟。
    pub fn data_delay(mut self, delay: Duration) -> Self {
        self.data_delay = delay;
        self
    }

    /// 收到 `DATA` 终止符后立即关闭连接，不返回状态码。
    pub fn drop_after_data(mut self, drop_conn: bool) -> Self {
        self.drop_after_data = drop_conn;
        self
    }
}

/// 并发连接计数器。
#[derive(Debug, Default)]
struct SmtpMetrics {
    /// 累计已接受连接数。
    total: AtomicUsize,
    /// 当前活跃连接数。
    active: AtomicUsize,
    /// 历史峰值活跃连接数。
    peak: AtomicUsize,
}

impl SmtpMetrics {
    fn on_open(&self) {
        self.total.fetch_add(1, Ordering::AcqRel);
        let active = self.active.fetch_add(1, Ordering::AcqRel) + 1;
        self.peak.fetch_max(active, Ordering::AcqRel);
    }

    fn on_close(&self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 活跃连接 RAII 守卫。
struct ActiveGuard<'a>(&'a SmtpMetrics);

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.on_close();
    }
}

/// 共享的 SMTP 记录容器。
#[derive(Debug, Default)]
struct SmtpRecords {
    /// 已接收邮件列表。
    messages: Mutex<Vec<RecordedEmail>>,
    /// 已接收命令列表。
    commands: Mutex<Vec<String>>,
}

/// 可并发服务的离线 SMTP 协议替身。
pub struct SmtpMockServer {
    /// 监听的回环地址。
    address: SocketAddr,
    /// 停止信号。
    stop: Arc<AtomicBool>,
    /// 连接统计。
    metrics: Arc<SmtpMetrics>,
    /// 命令与邮件记录。
    records: Arc<SmtpRecords>,
    /// 活跃连接句柄。
    active_streams: Arc<Mutex<Vec<TcpStream>>>,
    /// 后台监听线程。
    worker: Option<JoinHandle<()>>,
}

impl fmt::Debug for SmtpMockServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SmtpMockServer")
            .field("address", &self.address)
            .field("total_connections", &self.total_connections())
            .field("peak_active_connections", &self.peak_active_connections())
            .finish_non_exhaustive()
    }
}

impl SmtpMockServer {
    /// 按指定配置启动离线 SMTP 替身。
    pub fn start(config: SmtpMockConfig) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("绑定 SMTP 测试服务端口");
        let address = listener.local_addr().expect("读取 SMTP 测试服务端口");
        let tls_config = if matches!(
            config.security,
            SmtpSecurityMode::StartTls | SmtpSecurityMode::ImplicitTls
        ) {
            Some(tls::loopback_server_config())
        } else {
            None
        };

        let stop = Arc::new(AtomicBool::new(false));
        let metrics = Arc::new(SmtpMetrics::default());
        let records = Arc::new(SmtpRecords::default());
        let active_streams = Arc::new(Mutex::new(Vec::new()));
        let config = Arc::new(config);

        let worker_stop = Arc::clone(&stop);
        let worker_metrics = Arc::clone(&metrics);
        let worker_records = Arc::clone(&records);
        let worker_streams = Arc::clone(&active_streams);
        let worker = thread::spawn(move || {
            let mut handles = Vec::new();
            while !worker_stop.load(Ordering::Acquire) {
                let (stream, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(_) if worker_stop.load(Ordering::Acquire) => break,
                    Err(error) => panic!("接收 SMTP 测试连接失败: {error}"),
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
                let cfg = Arc::clone(&config);
                let tls_cfg = tls_config.clone();
                let metrics = Arc::clone(&worker_metrics);
                let records = Arc::clone(&worker_records);
                let stop = Arc::clone(&worker_stop);
                handles.push(thread::spawn(move || {
                    metrics.on_open();
                    let _active = ActiveGuard(&metrics);
                    serve_smtp_connection(stream, &cfg, tls_cfg, &records, &stop);
                }));
            }
            for handle in handles {
                let _ = handle.join();
            }
        });

        Self {
            address,
            stop,
            metrics,
            records,
            active_streams,
            worker: Some(worker),
        }
    }

    /// 返回监听地址。
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// 返回监听端口。
    pub fn port(&self) -> u16 {
        self.address.port()
    }

    /// 返回累计已建立连接数。
    pub fn total_connections(&self) -> usize {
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

    /// 重置峰值活跃连接数计数器。
    pub fn reset_peak_connections(&self) {
        let current = self.metrics.active.load(Ordering::Acquire);
        self.metrics.peak.store(current, Ordering::Release);
    }

    /// 返回已记录的完整邮件快照。
    pub fn recorded_messages(&self) -> Vec<RecordedEmail> {
        self.records
            .messages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 返回已记录的 SMTP 命令行快照。
    pub fn recorded_commands(&self) -> Vec<String> {
        self.records
            .commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Drop for SmtpMockServer {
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

/// 处理单个 SMTP TCP 连接（支持明文、`STARTTLS` 升级与隐式 TLS）。
fn serve_smtp_connection(
    stream: TcpStream,
    config: &SmtpMockConfig,
    tls_config: Option<Arc<ServerConfig>>,
    records: &SmtpRecords,
    stop: &AtomicBool,
) {
    match config.greeting_mode {
        SmtpGreetingMode::CloseImmediately => {
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        SmtpGreetingMode::Silent => {
            while !stop.load(Ordering::Acquire) {
                let mut buf = [0u8; 64];
                match (&stream).read(&mut buf) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(_) => break,
                }
            }
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        SmtpGreetingMode::Normal => {}
    }

    match config.security {
        SmtpSecurityMode::Plain => {
            let mut reader = BufReader::new(stream);
            if write_line(&mut reader, b"220 localhost ready\r\n").is_err() {
                return;
            }
            let _ = run_smtp_session(&mut reader, config, records, stop, false);
            let _ = reader.get_ref().shutdown(Shutdown::Both);
        }
        SmtpSecurityMode::ImplicitTls => {
            let Some(tls_cfg) = tls_config else { return };
            let Ok(conn) = ServerConnection::new(tls_cfg) else {
                return;
            };
            let mut reader = BufReader::new(StreamOwned::new(conn, stream));
            if write_line(&mut reader, b"220 localhost ready\r\n").is_err() {
                return;
            }
            let _ = run_smtp_session(&mut reader, config, records, stop, false);
            reader.get_mut().conn.send_close_notify();
            let _ = reader.get_mut().flush();
            let _ = reader.get_ref().sock.shutdown(Shutdown::Both);
        }
        SmtpSecurityMode::StartTls => {
            let Some(tls_cfg) = tls_config else { return };
            let mut plain = BufReader::new(stream);
            if write_line(&mut plain, b"220 localhost ready\r\n").is_err() {
                return;
            }
            let upgraded = run_smtp_session(&mut plain, config, records, stop, true);
            if upgraded {
                let raw_stream = plain.into_inner();
                let Ok(conn) = ServerConnection::new(tls_cfg) else {
                    return;
                };
                let mut tls_reader = BufReader::new(StreamOwned::new(conn, raw_stream));
                let _ = run_smtp_session(&mut tls_reader, config, records, stop, false);
                tls_reader.get_mut().conn.send_close_notify();
                let _ = tls_reader.get_mut().flush();
                let _ = tls_reader.get_ref().sock.shutdown(Shutdown::Both);
            } else {
                let _ = plain.get_ref().shutdown(Shutdown::Both);
            }
        }
    }
}

/// 驱动 SMTP 会话命令循环；若客户端发起 `STARTTLS` 并获准升级，返回 `true`。
fn run_smtp_session<S: Read + Write>(
    reader: &mut BufReader<S>,
    config: &SmtpMockConfig,
    records: &SmtpRecords,
    stop: &AtomicBool,
    offer_starttls: bool,
) -> bool {
    let mut line = String::new();
    let mut mail_from = String::new();
    let mut rcpt_to = Vec::new();

    while !stop.load(Ordering::Acquire) {
        line.clear();
        let read = match reader.read_line(&mut line) {
            Ok(n) => n,
            Err(_) => return false,
        };
        if read == 0 {
            return false;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        records
            .commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(trimmed.to_owned());

        let upper = trimmed.to_ascii_uppercase();
        if upper.starts_with("EHLO ") || upper == "EHLO" {
            let reply = if offer_starttls {
                b"250-localhost\r\n250 STARTTLS\r\n".as_slice()
            } else {
                b"250-localhost\r\n250 AUTH PLAIN LOGIN\r\n".as_slice()
            };
            if write_line(reader, reply).is_err() {
                return false;
            }
        } else if upper.starts_with("HELO ") || upper == "HELO" {
            if write_line(reader, b"250 localhost\r\n").is_err() {
                return false;
            }
        } else if upper == "STARTTLS" && offer_starttls {
            if write_line(reader, b"220 2.0.0 ready to start TLS\r\n").is_err() {
                return false;
            }
            return true;
        } else if upper.starts_with("AUTH PLAIN") {
            let inline = trimmed.split_ascii_whitespace().nth(2);
            let encoded = match inline {
                Some(tok) => tok.to_owned(),
                None => {
                    if write_line(reader, b"334 \r\n").is_err() {
                        return false;
                    }
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return false;
                    }
                    line.trim().to_owned()
                }
            };
            if verify_auth_plain(&encoded, &config.expected_auth) {
                if write_line(reader, b"235 2.7.0 authenticated\r\n").is_err() {
                    return false;
                }
            } else if write_line(reader, b"535 5.7.8 authentication failed\r\n").is_err() {
                return false;
            }
        } else if upper == "AUTH LOGIN" {
            if write_line(reader, b"334 VXNlcm5hbWU6\r\n").is_err() {
                return false;
            }
            let mut user_line = String::new();
            if reader.read_line(&mut user_line).unwrap_or(0) == 0 {
                return false;
            }
            if write_line(reader, b"334 UGFzc3dvcmQ6\r\n").is_err() {
                return false;
            }
            let mut pass_line = String::new();
            if reader.read_line(&mut pass_line).unwrap_or(0) == 0 {
                return false;
            }
            let ok = match &config.expected_auth {
                None => true,
                Some((u, p)) => {
                    decode_base64(user_line.trim()).as_deref() == Some(u.as_bytes())
                        && decode_base64(pass_line.trim()).as_deref() == Some(p.as_bytes())
                }
            };
            let reply = if ok {
                b"235 2.7.0 authenticated\r\n".as_slice()
            } else {
                b"535 5.7.8 authentication failed\r\n".as_slice()
            };
            if write_line(reader, reply).is_err() {
                return false;
            }
        } else if upper.starts_with("MAIL FROM:") {
            mail_from = trimmed["MAIL FROM:".len()..].trim().to_owned();
            rcpt_to.clear();
            let reply = config
                .mail_from_reply
                .as_deref()
                .unwrap_or(b"250 2.1.0 ok\r\n");
            if write_line(reader, reply).is_err() {
                return false;
            }
        } else if upper.starts_with("RCPT TO:") {
            rcpt_to.push(trimmed["RCPT TO:".len()..].trim().to_owned());
            let reply = config
                .rcpt_to_reply
                .as_deref()
                .unwrap_or(b"250 2.1.5 ok\r\n");
            if write_line(reader, reply).is_err() {
                return false;
            }
        } else if upper == "DATA" {
            if write_line(reader, b"354 end data with <CR><LF>.<CR><LF>\r\n").is_err() {
                return false;
            }
            let mut data = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => return false,
                    Ok(_) => {}
                }
                if line == ".\r\n" || line == ".\n" {
                    break;
                }
                // 按 RFC 5321 还原透明点填充（`..` -> `.`）。
                if let Some(unstuffed) = line.strip_prefix("..") {
                    data.push('.');
                    data.push_str(unstuffed);
                } else {
                    data.push_str(&line);
                }
            }
            records
                .messages
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(RecordedEmail {
                    mail_from: std::mem::take(&mut mail_from),
                    rcpt_to: std::mem::take(&mut rcpt_to),
                    data,
                });
            if !config.data_delay.is_zero() {
                thread::sleep(config.data_delay);
            }
            if config.drop_after_data {
                return false;
            }
            if write_line(reader, &config.data_reply).is_err() {
                return false;
            }
        } else if upper == "NOOP" || upper == "RSET" {
            if upper == "RSET" {
                mail_from.clear();
                rcpt_to.clear();
            }
            if write_line(reader, b"250 ok\r\n").is_err() {
                return false;
            }
        } else if upper == "QUIT" {
            let _ = write_line(reader, b"221 bye\r\n");
            return false;
        } else if write_line(reader, b"502 command not implemented\r\n").is_err() {
            return false;
        }
    }
    false
}

/// 写入一行响应并立即刷新。
fn write_line<S: Read + Write>(reader: &mut BufReader<S>, bytes: &[u8]) -> std::io::Result<()> {
    reader.get_mut().write_all(bytes)?;
    reader.get_mut().flush()
}

/// 校验 `AUTH PLAIN` Base64 凭据（格式：`[authzid]\0authcid\0passwd`）。
fn verify_auth_plain(encoded: &str, expected: &Option<(String, String)>) -> bool {
    let Some((expected_user, expected_pass)) = expected else {
        return true;
    };
    let Some(decoded) = decode_base64(encoded) else {
        return false;
    };
    let mut parts = decoded.split(|&b| b == 0);
    let _authzid = parts.next();
    let user = parts.next();
    let pass = parts.next();
    user == Some(expected_user.as_bytes()) && pass == Some(expected_pass.as_bytes())
}

/// 最小自包含 Base64 解码器，仅供测试替身校验 SMTP `AUTH` 凭据。
fn decode_base64(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Some(out)
}
