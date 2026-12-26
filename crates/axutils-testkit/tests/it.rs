//! `axutils-testkit` 四大离线协议替身端到端自检测试。

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use axutils_testkit::{
    http::{GatedHttpServer, HttpMockResponse, HttpMockServer},
    redis::{CLUSTER_SLOT_COUNT, RespClusterMock, RespMockServer, key_slot},
    smtp::{SmtpGreetingMode, SmtpMockConfig, SmtpMockServer, SmtpSecurityMode},
    sql::{SqlWireStub, encode_mysql_err_packet, encode_postgres_error_frame},
    tls::{FIXTURE_CA_PEM, loopback_server_config},
};
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, StreamOwned,
    crypto::ring,
    pki_types::{CertificateDer, ServerName, pem::PemObject},
};

fn loopback_tls_stream(addr: std::net::SocketAddr) -> StreamOwned<ClientConnection, TcpStream> {
    let mut roots = RootCertStore::empty();
    let ca = CertificateDer::from_pem_slice(FIXTURE_CA_PEM).unwrap();
    roots.add(ca).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(ring::default_provider());
    let cfg = Arc::new(
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let tcp = TcpStream::connect(addr).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    tcp.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
    let name = ServerName::try_from("localhost").unwrap();
    let conn = ClientConnection::new(cfg, name).unwrap();
    StreamOwned::new(conn, tcp)
}

fn send_resp(stream: &mut TcpStream, args: &[&str]) -> String {
    let mut buf = format!("*{}\r\n", args.len()).into_bytes();
    for arg in args {
        buf.extend_from_slice(format!("${}\r\n{}\r\n", arg.len(), arg).as_bytes());
    }
    stream.write_all(&buf).unwrap();
    stream.flush().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    if let Some(rest) = line.strip_prefix('$') {
        let len: isize = rest.trim().parse().unwrap();
        if len >= 0 {
            let mut body = vec![0u8; len as usize + 2];
            reader.read_exact(&mut body).unwrap();
            line.push_str(&String::from_utf8_lossy(&body));
        }
    } else if let Some(rest) = line.strip_prefix('*') {
        let count: usize = rest.trim().parse().unwrap();
        for _ in 0..count {
            let mut sub = String::new();
            reader.read_line(&mut sub).unwrap();
            line.push_str(&sub);
        }
    }
    line
}

#[test]
fn redis_single_mock_handles_commands_slots_and_metrics() {
    let server = RespMockServer::start_static(|cmd| match cmd[0].as_str() {
        "PING" => Some(b"+PONG\r\n"),
        _ => Some(b"+OK\r\n"),
    });
    server.set_handshake_delay(Duration::from_millis(15));
    assert!(server.url().starts_with("redis://127.0.0.1:"));

    let mut conn = TcpStream::connect(server.address()).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    assert_eq!(send_resp(&mut conn, &["PING"]), "+PONG\r\n");

    let start = Instant::now();
    let slots = send_resp(&mut conn, &["CLUSTER", "SLOTS"]);
    assert!(start.elapsed() >= Duration::from_millis(10));
    assert!(slots.starts_with("*1\r\n"));

    assert_eq!(server.handshake_count(), 1);
    assert_eq!(server.connection_count(), 1);
    assert!(server.peak_active_connections() >= 1);
    assert_eq!(server.commands(), vec!["PING", "CLUSTER"]);
}

#[test]
fn redis_cluster_mock_supports_topology_moved_ask_and_kv() {
    assert_eq!(key_slot(b"{user}:1"), key_slot(b"{user}:2"));
    assert_ne!(key_slot(b"{}a"), key_slot(b"{}b"));
    assert!(key_slot(b"sample") < CLUSTER_SLOT_COUNT);

    let cluster = RespClusterMock::builder()
        .nodes(3)
        .handshake_delay(Duration::from_millis(10))
        .build();
    let addrs = cluster.node_addresses();
    assert_eq!(addrs.len(), 3);
    assert_eq!(cluster.node_urls().len(), 3);
    assert_eq!(cluster.node_slot_range(0).0, 0);
    assert_eq!(cluster.node_slot_range(2).1, CLUSTER_SLOT_COUNT - 1);

    // 验证 CLUSTER NODES 包含 myself,master 与所有节点。
    let mut node0 = TcpStream::connect(addrs[0]).unwrap();
    node0
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let nodes_reply = send_resp(&mut node0, &["CLUSTER", "NODES"]);
    assert!(nodes_reply.contains("myself,master"));
    assert!(nodes_reply.contains(&addrs[1].port().to_string()));
    assert!(nodes_reply.contains(&addrs[2].port().to_string()));
    assert_eq!(cluster.handshake_count(), 1);

    // 找到属于 node1 的键，在 node0 上访问应触发 -MOVED。
    let key_on_1 = (0..10_000)
        .map(|i| format!("k{i}"))
        .find(|k| cluster.owner_of_key(k.as_bytes()) == 1)
        .unwrap();
    let moved = send_resp(&mut node0, &["GET", &key_on_1]);
    assert!(moved.starts_with("-MOVED "), "unexpected: {moved}");
    assert!(moved.contains(&addrs[1].port().to_string()));

    // 在归属节点 node1 上 SET/GET 正常读写。
    let mut node1 = TcpStream::connect(addrs[1]).unwrap();
    node1
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    assert_eq!(
        send_resp(&mut node1, &["SET", &key_on_1, "val1"]),
        "+OK\r\n"
    );
    let got = send_resp(&mut node1, &["GET", &key_on_1]);
    assert!(got.contains("val1"), "unexpected: {got}");

    // 注入 -ASK 并验证 ASKING 一次性放行语义。
    let slot = key_slot(key_on_1.as_bytes());
    cluster.set_ask_redirect(slot, Some(2));
    let ask = send_resp(&mut node1, &["GET", &key_on_1]);
    assert!(ask.starts_with("-ASK "), "unexpected: {ask}");
    assert!(ask.contains(&addrs[2].port().to_string()));
    assert_eq!(send_resp(&mut node1, &["ASKING"]), "+OK\r\n");
    let after_asking = send_resp(&mut node1, &["GET", &key_on_1]);
    assert!(after_asking.contains("val1"), "unexpected: {after_asking}");

    // 后续命令未再发 ASKING，应再次收到 -ASK。
    let ask_again = send_resp(&mut node1, &["GET", &key_on_1]);
    assert!(ask_again.starts_with("-ASK "), "unexpected: {ask_again}");

    assert!(cluster.total_connections() >= 2);
    assert!(cluster.peak_active_connections() >= 2);
    assert!(!cluster.node_commands(0).is_empty());
    let _ = loopback_server_config();
}

#[test]
fn smtp_mock_supports_plain_auth_record_and_peak_connections() {
    let server = SmtpMockServer::start(
        SmtpMockConfig::default()
            .security(SmtpSecurityMode::Plain)
            .expected_auth("user", "pass")
            .data_delay(Duration::from_millis(60)),
    );

    // 并发建立 4 条会话并验证峰值活跃连接数统计。
    let addr = server.address();
    let handles: Vec<_> = (0..4)
        .map(|i| {
            thread::spawn(move || {
                let tcp = TcpStream::connect(addr).unwrap();
                tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut reader = BufReader::new(tcp);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with("220 "));

                reader
                    .get_mut()
                    .write_all(b"EHLO test.invalid\r\n")
                    .unwrap();
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line.starts_with("250 ") {
                        break;
                    }
                }
                // base64("\0user\0pass") = "AHVzZXIAcGFzcw=="
                reader
                    .get_mut()
                    .write_all(b"AUTH PLAIN AHVzZXIAcGFzcw==\r\n")
                    .unwrap();
                line.clear();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with("235 "), "unexpected auth: {line}");

                reader
                    .get_mut()
                    .write_all(b"MAIL FROM:<a@example.invalid>\r\n")
                    .unwrap();
                line.clear();
                reader.read_line(&mut line).unwrap();
                reader
                    .get_mut()
                    .write_all(b"RCPT TO:<b@example.invalid>\r\n")
                    .unwrap();
                line.clear();
                reader.read_line(&mut line).unwrap();
                reader.get_mut().write_all(b"DATA\r\n").unwrap();
                line.clear();
                reader.read_line(&mut line).unwrap();
                let payload = format!("Subject: msg-{i}\r\n\r\n..leading-dot\r\n.\r\n");
                reader.get_mut().write_all(payload.as_bytes()).unwrap();
                line.clear();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with("250 "));
                reader.get_mut().write_all(b"QUIT\r\n").unwrap();
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }

    assert_eq!(server.total_connections(), 4);
    assert!(server.peak_active_connections() >= 2);
    let msgs = server.recorded_messages();
    assert_eq!(msgs.len(), 4);
    assert!(msgs.iter().all(|m| m.data.contains(".leading-dot")));
    assert!(msgs.iter().all(|m| !m.data.contains("..leading-dot")));

    // 校验错误凭据返回 535 与关闭问候模式。
    let mut bad = BufReader::new(TcpStream::connect(addr).unwrap());
    let mut line = String::new();
    bad.read_line(&mut line).unwrap();
    bad.get_mut()
        .write_all(b"AUTH PLAIN AHRlc3QAd3Jvbmc=\r\n")
        .unwrap();
    line.clear();
    bad.read_line(&mut line).unwrap();
    assert!(line.starts_with("535 "));

    let closed = SmtpMockServer::start(
        SmtpMockConfig::default().greeting_mode(SmtpGreetingMode::CloseImmediately),
    );
    let mut s = TcpStream::connect(closed.address()).unwrap();
    let mut buf = [0u8; 8];
    assert_eq!(s.read(&mut buf).unwrap(), 0);
}

#[test]
fn smtp_mock_supports_implicit_tls_and_starttls() {
    let implicit =
        SmtpMockServer::start(SmtpMockConfig::default().security(SmtpSecurityMode::ImplicitTls));
    let mut tls = BufReader::new(loopback_tls_stream(implicit.address()));
    let mut line = String::new();
    tls.read_line(&mut line).unwrap();
    assert!(line.starts_with("220 "));
    tls.get_mut().write_all(b"QUIT\r\n").unwrap();

    let starttls =
        SmtpMockServer::start(SmtpMockConfig::default().security(SmtpSecurityMode::StartTls));
    let mut plain = BufReader::new(TcpStream::connect(starttls.address()).unwrap());
    line.clear();
    plain.read_line(&mut line).unwrap();
    assert!(line.starts_with("220 "));
    plain.get_mut().write_all(b"EHLO localhost\r\n").unwrap();
    loop {
        line.clear();
        plain.read_line(&mut line).unwrap();
        if line.starts_with("250 ") {
            break;
        }
    }
    plain.get_mut().write_all(b"STARTTLS\r\n").unwrap();
    line.clear();
    plain.read_line(&mut line).unwrap();
    assert!(line.starts_with("220 "));
}

#[test]
fn http_mock_supports_sequence_chunked_tls_and_gated_concurrency() {
    let seq = HttpMockServer::start_sequence(vec![
        HttpMockResponse::status(503, b"retry".to_vec()),
        HttpMockResponse::json(200, br#"{"ok":true}"#.to_vec()).with_header("X-Test", "1"),
    ]);
    let mut resp1 = String::new();
    {
        let mut s = TcpStream::connect(seq.address()).unwrap();
        s.write_all(b"GET /a HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        s.read_to_string(&mut resp1).unwrap();
    }
    assert!(resp1.starts_with("HTTP/1.1 503 "));

    let mut resp2 = String::new();
    {
        let mut s = TcpStream::connect(seq.address()).unwrap();
        s.write_all(
            b"POST /b HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
        )
        .unwrap();
        s.read_to_string(&mut resp2).unwrap();
    }
    assert!(resp2.starts_with("HTTP/1.1 200 "));
    assert!(resp2.contains("X-Test: 1"));
    assert_eq!(seq.request_count(), 2);
    assert_eq!(seq.requests()[1].body, b"hello");

    let tls_srv =
        HttpMockServer::start_tls_handler(|req, _| HttpMockResponse::ok(req.path.as_bytes()));
    assert!(tls_srv.url().starts_with("https://localhost:"));
    let mut tls_resp = String::new();
    {
        let mut s = loopback_tls_stream(tls_srv.address());
        s.write_all(b"GET /secure HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        s.read_to_string(&mut tls_resp).unwrap();
    }
    assert!(tls_resp.contains("/secure"));
}

#[test]
fn gated_http_server_serves_immediate_while_holding_gated_request() {
    let (base_url, mut gated) =
        GatedHttpServer::spawn("/slow", b"slow-ok", vec![("/fast", b"fast-ok")]);
    let addr: std::net::SocketAddr = base_url.strip_prefix("http://").unwrap().parse().unwrap();
    let slow_thread = thread::spawn(move || {
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(b"GET /slow HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    });
    assert_eq!(gated.wait_gated_arrived(Duration::from_secs(2)), "/slow");

    let mut fast_out = String::new();
    {
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(b"GET /fast HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        s.read_to_string(&mut fast_out).unwrap();
    }
    assert!(fast_out.ends_with("fast-ok"));

    gated.release_gated();
    assert!(slow_thread.join().unwrap().ends_with("slow-ok"));
    gated.finish();
}

#[test]
fn sql_wire_stub_emits_postgres_and_mysql_sqlstate_frames() {
    let pg_frame = encode_postgres_error_frame(*b"23505", "duplicate key");
    assert_eq!(pg_frame[0], b'E');
    assert!(pg_frame.windows(5).any(|w| w == b"23505"));

    let my_frame = encode_mysql_err_packet(1062, *b"23000", "duplicate", 0);
    assert_eq!(my_frame[4], 0xFF);
    assert_eq!(u16::from_le_bytes([my_frame[5], my_frame[6]]), 1062);
    assert_eq!(my_frame[7], b'#');
    assert_eq!(&my_frame[8..13], b"23000");

    // 验证 PostgreSQL SSLRequest 降级与 ErrorResponse 发送。
    let pg_stub = SqlWireStub::start_postgres_error(*b"40001", "serialization failure");
    assert!(pg_stub.postgres_url().starts_with("postgres://"));
    let mut pg = TcpStream::connect(pg_stub.address()).unwrap();
    pg.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    // 发送 SSLRequest (len=8, code=80877103)
    pg.write_all(&8u32.to_be_bytes()).unwrap();
    pg.write_all(&80_877_103u32.to_be_bytes()).unwrap();
    let mut ssl_reply = [0u8; 1];
    pg.read_exact(&mut ssl_reply).unwrap();
    assert_eq!(ssl_reply, [b'N']);
    // 发送最小 StartupMessage (len=8, proto=3.0)
    pg.write_all(&8u32.to_be_bytes()).unwrap();
    pg.write_all(&196_608u32.to_be_bytes()).unwrap();
    let mut resp = Vec::new();
    pg.read_to_end(&mut resp).unwrap();
    assert_eq!(resp[0], b'E');
    assert!(resp.windows(5).any(|w| w == b"40001"));
    assert_eq!(pg_stub.connection_count(), 1);

    // 验证 PostgreSQL QueryError 模式完成握手后在 'Q' 上返回 40P01。
    let pg_q = SqlWireStub::start_postgres_query_error(*b"40P01", "deadlock detected");
    let mut q = TcpStream::connect(pg_q.address()).unwrap();
    q.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    q.write_all(&8u32.to_be_bytes()).unwrap();
    q.write_all(&196_608u32.to_be_bytes()).unwrap();
    let mut ready = [0u8; 15];
    q.read_exact(&mut ready).unwrap();
    assert_eq!(ready[0], b'R');
    assert_eq!(ready[9], b'Z');
    // 发送简单查询 'Q' + len(6) + "X\0"
    q.write_all(b"Q").unwrap();
    q.write_all(&6u32.to_be_bytes()).unwrap();
    q.write_all(b"X\0").unwrap();
    let mut qerr_head = [0u8; 5];
    q.read_exact(&mut qerr_head).unwrap();
    assert_eq!(qerr_head[0], b'E');
    let body_len = u32::from_be_bytes([qerr_head[1], qerr_head[2], qerr_head[3], qerr_head[4]]) - 4;
    let mut qerr_body = vec![0u8; body_len as usize];
    q.read_exact(&mut qerr_body).unwrap();
    assert!(qerr_body.windows(5).any(|w| w == b"40P01"));
    q.write_all(b"X").unwrap();
    q.write_all(&4u32.to_be_bytes()).unwrap();

    // 验证 MySQL ERR_Packet 初始握手返回。
    let my_stub = SqlWireStub::start_mysql_error(1213, *b"40001", "deadlock");
    assert!(my_stub.mysql_url().starts_with("mysql://"));
    let mut my = TcpStream::connect(my_stub.address()).unwrap();
    my.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut my_resp = Vec::new();
    my.read_to_end(&mut my_resp).unwrap();
    assert_eq!(my_resp[4], 0xFF);
    assert_eq!(u16::from_le_bytes([my_resp[5], my_resp[6]]), 1213);
    assert_eq!(&my_resp[8..13], b"40001");
}
