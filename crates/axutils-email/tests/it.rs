//! `axutils-email` 集成测试套件：离线验证地址/附件防注入、双栈三安全模式、并发池上限、
//! `GlobalCell` 隔离与全链路脱敏契约。

use std::time::Duration;

use axutils_core::error::{ErrorCategory, ErrorMeta};
#[cfg(feature = "async")]
use axutils_email::AsyncEmailClient;
#[cfg(feature = "sync")]
use axutils_email::EmailClient;
#[cfg(feature = "global")]
use axutils_email::global;
use axutils_email::{
    EmailAttachment, EmailBody, EmailConfig, EmailError, EmailMessage, EmailSecurity,
    EmailTransportErrorKind,
};
#[cfg(feature = "async")]
use axutils_testkit::smtp::SmtpGreetingMode;
#[cfg(any(feature = "sync", feature = "async"))]
use axutils_testkit::{
    smtp::{SmtpMockConfig, SmtpMockServer, SmtpSecurityMode},
    tls::FIXTURE_CA_PEM,
};

#[cfg(any(feature = "sync", feature = "async"))]
fn mock_config(
    port: u16,
    security: EmailSecurity,
    user: &str,
    pass: &str,
    max_connections: usize,
) -> EmailConfig {
    let mut builder = EmailConfig::builder()
        .host("localhost")
        .port(port)
        .security(security)
        .credentials(user, pass)
        .from_email("sender@example.com")
        .from_name("Axutils Test")
        .timeout(Duration::from_secs(5))
        .max_connections(max_connections)
        .idle_timeout(Duration::from_secs(30));
    if matches!(
        security,
        EmailSecurity::StartTls | EmailSecurity::ImplicitTls
    ) {
        builder = builder.tls_ca_pem(FIXTURE_CA_PEM);
    }
    builder.build().expect("valid test email config")
}

#[test]
fn config_message_attachment_validation_and_redaction_hold() {
    let cfg = EmailConfig::builder()
        .host("smtp.example.com")
        .port(465)
        .security(EmailSecurity::ImplicitTls)
        .credentials("secret-user", "secret-pass")
        .from_email("sender@example.com")
        .from_name("Secret Display Name")
        .build()
        .expect("valid config");
    assert_eq!(cfg.port(), 465);
    assert_eq!(cfg.security(), EmailSecurity::ImplicitTls);
    assert_eq!(cfg.timeout(), Duration::from_secs(30));
    assert_eq!(cfg.max_connections(), 10);
    assert_eq!(cfg.idle_timeout(), Duration::from_secs(60));
    let dbg = format!("{cfg:?}");
    for secret in [
        "smtp.example.com",
        "secret-user",
        "secret-pass",
        "sender@example.com",
        "Secret Display Name",
    ] {
        assert!(!dbg.contains(secret), "config debug leaked {secret}: {dbg}");
    }

    assert!(matches!(
        EmailConfig::builder()
            .host("127.0.0.1")
            .port(25)
            .from_email("sender@example.com")
            .build(),
        Err(EmailError::InvalidConfig { field: "host" })
    ));
    assert!(matches!(
        EmailConfig::builder()
            .host("smtp.example.com")
            .port(0)
            .from_email("sender@example.com")
            .build(),
        Err(EmailError::InvalidConfig { field: "port" })
    ));
    assert!(matches!(
        EmailConfig::builder()
            .host("smtp.example.com")
            .port(465)
            .from_email("sender@example.com")
            .max_connections(0)
            .build(),
        Err(EmailError::InvalidConfig {
            field: "max_connections"
        })
    ));

    // 地址与主题防注入校验。
    assert!(matches!(
        EmailMessage::text(
            vec!["victim@example.com\r\nBcc: evil@example.com".to_owned()],
            "hello",
            "body"
        ),
        Err(EmailError::InvalidRecipient { index: 0 })
    ));
    assert!(matches!(
        EmailMessage::text(
            vec!["user@example.com".to_owned()],
            "line1\r\nInjected: yes",
            "body"
        ),
        Err(EmailError::InvalidMessage { field: "subject" })
    ));

    // 附件防路径穿越与控制字符校验。
    assert!(matches!(
        EmailAttachment::new("../evil.txt", "text/plain", b"x".as_slice()),
        Err(EmailError::InvalidAttachment {
            index: 0,
            field: "filename"
        })
    ));
    assert!(matches!(
        EmailAttachment::new("ok.txt", "text/plain\r\nX-Evil: 1", b"x".as_slice()),
        Err(EmailError::InvalidAttachment {
            index: 0,
            field: "content_type"
        })
    ));
    let attachment = EmailAttachment::new("report.txt", "text/plain", b"hello".as_slice())
        .expect("valid attachment");
    assert_eq!(attachment.len(), 5);
    assert!(!attachment.is_empty());
    assert!(!format!("{attachment:?}").contains("report.txt"));

    let message = EmailMessage::builder()
        .to("to@example.com")
        .cc("cc@example.com")
        .bcc("bcc@example.com")
        .subject("secret-subject")
        .html_body("<p>secret-body</p>")
        .attachment(attachment)
        .build()
        .expect("valid multipart message");
    let msg_dbg = format!("{message:?}");
    for secret in [
        "to@example.com",
        "cc@example.com",
        "bcc@example.com",
        "secret-subject",
        "secret-body",
    ] {
        assert!(!msg_dbg.contains(secret), "message debug leaked {secret}");
    }
    let body_dbg = format!("{:?}", EmailBody::Text("secret-text".to_owned()));
    assert!(!body_dbg.contains("secret-text"));

    // ErrorMeta 与 source() 脱敏校验。
    let err = EmailError::Transport(EmailTransportErrorKind::Authentication);
    assert_eq!(err.category(), ErrorCategory::Auth);
    assert_eq!(err.error_code(), "email_auth");
    assert!(std::error::Error::source(&err).is_none());
    assert!(!err.to_string().is_empty());
    let timeout_err = EmailError::Transport(EmailTransportErrorKind::Timeout);
    assert!(timeout_err.is_timeout());
    assert!(timeout_err.is_retryable());
}

#[cfg(feature = "sync")]
#[test]
fn sync_client_sends_plain_starttls_implicit_tls_with_attachments() {
    for (mock_sec, client_sec) in [
        (SmtpSecurityMode::Plain, EmailSecurity::Plain),
        (SmtpSecurityMode::StartTls, EmailSecurity::StartTls),
        (SmtpSecurityMode::ImplicitTls, EmailSecurity::ImplicitTls),
    ] {
        let server = SmtpMockServer::start(
            SmtpMockConfig::default()
                .security(mock_sec)
                .expected_auth("alice", "s3cr3t"),
        );
        let client = EmailClient::new(mock_config(server.port(), client_sec, "alice", "s3cr3t", 4))
            .expect("sync client");
        let message = EmailMessage::builder()
            .to("to@example.com")
            .cc("cc@example.com")
            .bcc("bcc@example.com")
            .subject("Sync Test")
            .text_body("hello from sync")
            .attachment(
                EmailAttachment::new("note.txt", "text/plain", b"payload".as_slice())
                    .expect("attachment"),
            )
            .build()
            .expect("message");
        client.send(message).expect("sync send succeeds");

        let recorded = server.recorded_messages();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].rcpt_to.len(), 3);
        assert!(recorded[0].data.contains("hello from sync"));
        assert!(recorded[0].data.contains("note.txt"));
    }

    // 验证同步认证失败与 550 拒绝分类。
    let auth_fail = SmtpMockServer::start(
        SmtpMockConfig::default()
            .security(SmtpSecurityMode::Plain)
            .expected_auth("alice", "right-pass"),
    );
    let client = EmailClient::new(mock_config(
        auth_fail.port(),
        EmailSecurity::Plain,
        "alice",
        "wrong-pass",
        2,
    ))
    .expect("sync client");
    let err = client
        .send(EmailMessage::text(vec!["to@example.com".to_owned()], "s", "b").unwrap())
        .unwrap_err();
    assert_eq!(
        err,
        EmailError::Transport(EmailTransportErrorKind::Authentication)
    );

    let reject = SmtpMockServer::start(
        SmtpMockConfig::default()
            .security(SmtpSecurityMode::Plain)
            .data_reply(b"550 rejected private-detail\r\n"),
    );
    let client = EmailClient::new(mock_config(
        reject.port(),
        EmailSecurity::Plain,
        "alice",
        "pass",
        2,
    ))
    .expect("sync client");
    let err = client
        .send(EmailMessage::text(vec!["to@example.com".to_owned()], "s", "b").unwrap())
        .unwrap_err();
    assert_eq!(
        err,
        EmailError::Transport(EmailTransportErrorKind::SmtpResponse)
    );
    assert!(!err.to_string().contains("private-detail"));
}

#[cfg(feature = "async")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn async_client_sends_all_security_modes_and_caps_concurrency() {
    use tokio::task::JoinSet;

    for (mock_sec, client_sec) in [
        (SmtpSecurityMode::Plain, EmailSecurity::Plain),
        (SmtpSecurityMode::StartTls, EmailSecurity::StartTls),
        (SmtpSecurityMode::ImplicitTls, EmailSecurity::ImplicitTls),
    ] {
        let server = SmtpMockServer::start(
            SmtpMockConfig::default()
                .security(mock_sec)
                .expected_auth("bob", "t0p-secret"),
        );
        let client = AsyncEmailClient::new(mock_config(
            server.port(),
            client_sec,
            "bob",
            "t0p-secret",
            4,
        ))
        .expect("async client");
        let message = EmailMessage::html(
            vec!["rcpt@example.com".to_owned()],
            "Async Test",
            "<p>hello async</p>",
        )
        .expect("message");
        client.send(message).await.expect("async send succeeds");
        assert_eq!(server.recorded_messages().len(), 1);
        assert!(server.recorded_messages()[0].data.contains("hello async"));
    }

    // 64 并发压测：断言活跃连接峰值严格不超过 max_connections = 4。
    const MAX_CONNS: usize = 4;
    const TOTAL_TASKS: usize = 64;
    let server = SmtpMockServer::start(
        SmtpMockConfig::default()
            .security(SmtpSecurityMode::Plain)
            .data_delay(Duration::from_millis(15)),
    );
    let client = AsyncEmailClient::new(
        EmailConfig::builder()
            .host("localhost")
            .port(server.port())
            .security(EmailSecurity::Plain)
            .from_email("sender@example.com")
            .timeout(Duration::from_secs(10))
            .max_connections(MAX_CONNS)
            .build()
            .expect("concurrency config"),
    )
    .expect("async client");
    let mut set = JoinSet::new();
    for idx in 0..TOTAL_TASKS {
        let client = client.clone();
        set.spawn(async move {
            let msg = EmailMessage::text(
                vec!["rcpt@example.com".to_owned()],
                format!("msg-{idx}"),
                "payload",
            )
            .expect("msg");
            client.send(msg).await
        });
    }
    while let Some(joined) = set.join_next().await {
        joined.expect("task join").expect("concurrent send ok");
    }
    assert_eq!(server.recorded_messages().len(), TOTAL_TASKS);
    assert!(
        server.peak_active_connections() <= MAX_CONNS,
        "peak active connections {} exceeded cap {MAX_CONNS}",
        server.peak_active_connections()
    );

    // 静默问候触发超时分类。
    let silent = SmtpMockServer::start(
        SmtpMockConfig::default()
            .security(SmtpSecurityMode::Plain)
            .greeting_mode(SmtpGreetingMode::Silent),
    );
    let client = AsyncEmailClient::new(
        EmailConfig::builder()
            .host("localhost")
            .port(silent.port())
            .security(EmailSecurity::Plain)
            .from_email("sender@example.com")
            .timeout(Duration::from_secs(1))
            .max_connections(2)
            .build()
            .expect("timeout config"),
    )
    .expect("timeout client");
    let err = client
        .send(EmailMessage::text(vec!["rcpt@example.com".to_owned()], "s", "b").unwrap())
        .await
        .unwrap_err();
    assert_eq!(err, EmailError::Transport(EmailTransportErrorKind::Timeout));
}

#[cfg(all(feature = "global", feature = "sync"))]
#[test]
fn global_cell_supports_scoped_override_and_take_for_sync_client() {
    let server = SmtpMockServer::start(SmtpMockConfig::default().security(SmtpSecurityMode::Plain));
    let client = EmailClient::new(
        EmailConfig::builder()
            .host("localhost")
            .port(server.port())
            .security(EmailSecurity::Plain)
            .from_email("sender@example.com")
            .build()
            .expect("config"),
    )
    .expect("client");

    let sent = global::global_sync().with_scoped(client, || {
        let active = global::global_sync().get().expect("scoped sync client");
        active.send(EmailMessage::text(vec!["a@example.com".to_owned()], "s", "b").unwrap())
    });
    sent.expect("scoped send succeeds");
    assert_eq!(server.recorded_messages().len(), 1);
    let _ = global::global_sync().take();
}

#[cfg(all(feature = "global", feature = "async"))]
#[tokio::test]
async fn global_cell_supports_scoped_async_override() {
    let server = SmtpMockServer::start(SmtpMockConfig::default().security(SmtpSecurityMode::Plain));
    let client = AsyncEmailClient::new(
        EmailConfig::builder()
            .host("localhost")
            .port(server.port())
            .security(EmailSecurity::Plain)
            .from_email("sender@example.com")
            .build()
            .expect("config"),
    )
    .expect("client");

    let sent = global::global_async()
        .with_scoped_async(client, async {
            let active = global::global_async().get().expect("scoped async client");
            active
                .send(EmailMessage::text(vec!["a@example.com".to_owned()], "s", "b").unwrap())
                .await
        })
        .await;
    sent.expect("scoped async send succeeds");
    assert_eq!(server.recorded_messages().len(), 1);
}

#[test]
fn all_error_variants_and_builders_cover_meta_and_redaction() {
    let config_err = EmailConfig::new(
        "smtp.example.com",
        465,
        EmailSecurity::ImplicitTls,
        "user",
        "pass",
        "sender@example.com",
    )
    .expect("convenience constructor");
    assert_eq!(config_err.port(), 465);

    let builder_dbg = format!(
        "{:?}",
        EmailConfig::builder()
            .host("secret.example.com")
            .port(587)
            .credentials("u", "p")
    );
    assert!(!builder_dbg.contains("secret.example.com"));

    let msg_builder_dbg = format!(
        "{:?}",
        EmailMessage::builder()
            .to("a@example.com")
            .subject("secret-subj")
            .text_body("secret-body")
    );
    assert!(!msg_builder_dbg.contains("a@example.com"));
    assert!(!msg_builder_dbg.contains("secret-subj"));

    let kinds = [
        (
            EmailTransportErrorKind::Connection,
            ErrorCategory::Unavailable,
            "email_connection",
            true,
        ),
        (
            EmailTransportErrorKind::Tls,
            ErrorCategory::Unavailable,
            "email_tls",
            false,
        ),
        (
            EmailTransportErrorKind::Authentication,
            ErrorCategory::Auth,
            "email_auth",
            false,
        ),
        (
            EmailTransportErrorKind::Timeout,
            ErrorCategory::Timeout,
            "email_timeout",
            true,
        ),
        (
            EmailTransportErrorKind::SmtpResponse,
            ErrorCategory::Unavailable,
            "email_smtp_response",
            false,
        ),
        (
            EmailTransportErrorKind::Network,
            ErrorCategory::Unavailable,
            "email_network",
            true,
        ),
        (
            EmailTransportErrorKind::Client,
            ErrorCategory::Internal,
            "email_client",
            false,
        ),
        (
            EmailTransportErrorKind::Shutdown,
            ErrorCategory::Unavailable,
            "email_shutdown",
            false,
        ),
    ];
    for (kind, cat, code, retryable) in kinds {
        let err = EmailError::Transport(kind);
        assert_eq!(err.category(), cat);
        assert_eq!(err.error_code(), code);
        assert_eq!(
            err.is_retryable(),
            retryable,
            "retryable mismatch for {kind:?}"
        );
        assert!(!err.to_string().is_empty());
        assert!(!format!("{err:?}").is_empty());
        assert!(!kind.to_string().is_empty());
        assert!(std::error::Error::source(&err).is_none());
    }

    assert!(matches!(
        EmailConfig::builder()
            .host("smtp.example.com")
            .port(465)
            .from_email("sender@example.com")
            .tls_ca_pem(Vec::new())
            .build(),
        Err(EmailError::InvalidConfig { field: "tls_ca" })
    ));
    assert!(matches!(
        EmailConfig::builder()
            .host("smtp.example.com")
            .port(465)
            .from_email("sender@example.com")
            .tls_ca_pem(vec![b'x'; 1024 * 1024 + 1])
            .build(),
        Err(EmailError::InvalidConfig { field: "tls_ca" })
    ));

    for (err, cat, code) in [
        (
            EmailError::InvalidConfig { field: "host" },
            ErrorCategory::Config,
            "email_invalid_config",
        ),
        (
            EmailError::InvalidMessage { field: "body" },
            ErrorCategory::InvalidInput,
            "email_invalid_message",
        ),
        (
            EmailError::InvalidRecipient { index: 2 },
            ErrorCategory::InvalidInput,
            "email_invalid_recipient",
        ),
        (
            EmailError::InvalidAttachment {
                index: 1,
                field: "size",
            },
            ErrorCategory::InvalidInput,
            "email_invalid_attachment",
        ),
        (
            EmailError::MessageBuild,
            ErrorCategory::Codec,
            "email_message_build",
        ),
    ] {
        assert_eq!(err.category(), cat);
        assert_eq!(err.error_code(), code);
        assert!(!err.to_string().is_empty());
        assert!(!format!("{err:?}").is_empty());
        assert!(std::error::Error::source(&err).is_none());
    }
}

#[cfg(feature = "async")]
#[test]
fn async_client_without_runtime_returns_client_error_and_redacts_debug() {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    let client = AsyncEmailClient::new(
        EmailConfig::builder()
            .host("smtp.example.com")
            .port(465)
            .security(EmailSecurity::ImplicitTls)
            .from_email("sender@example.com")
            .build()
            .expect("config"),
    )
    .expect("async client");
    assert!(format!("{client:?}").contains("AsyncEmailClient"));
    assert!(!format!("{client:?}").contains("smtp.example.com"));

    let mut fut =
        pin!(client.send(EmailMessage::text(vec!["a@example.com".to_owned()], "s", "b").unwrap()));
    let polled = fut.as_mut().poll(&mut Context::from_waker(Waker::noop()));
    assert!(matches!(
        polled,
        Poll::Ready(Err(EmailError::Transport(EmailTransportErrorKind::Client)))
    ));
}

#[cfg(all(feature = "sync", feature = "async"))]
#[tokio::test]
#[ignore = "需启动受控 Mailpit 容器（cargo xtask live-env up）后显式运行"]
async fn live_mailpit_sync_and_async_delivery() {
    use std::{
        io::{Read, Write},
        net::TcpStream,
    };

    let host = std::env::var("AXUTILS_LIVE_SMTP_HOST").unwrap_or_else(|_| "localhost".to_owned());
    let port: u16 = std::env::var("AXUTILS_LIVE_SMTP_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1025);
    let api_port: u16 = std::env::var("AXUTILS_LIVE_MAILPIT_API_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8025);

    let config = EmailConfig::builder()
        .host(&host)
        .port(port)
        .security(EmailSecurity::Plain)
        .credentials("axutils-live", "axutils-live-pass")
        .from_email("sender@axutils.test")
        .timeout(Duration::from_secs(5))
        .max_connections(4)
        .build()
        .expect("live Mailpit SMTP config");

    let sync_subject = format!("axutils-live-sync-{}", std::process::id());
    let sync_client = EmailClient::new(config).expect("live sync email client");
    let sync_message = EmailMessage::builder()
        .to("receiver@axutils.test")
        .subject(&sync_subject)
        .text_body("hello from live sync test")
        .attachment(
            EmailAttachment::new("live.txt", "text/plain", b"live payload".as_slice())
                .expect("live attachment"),
        )
        .build()
        .expect("live sync message");
    sync_client.send(sync_message).expect("live sync send");

    let async_config = EmailConfig::builder()
        .host(&host)
        .port(port)
        .security(EmailSecurity::Plain)
        .credentials("axutils-live", "axutils-live-pass")
        .from_email("sender@axutils.test")
        .timeout(Duration::from_secs(5))
        .max_connections(4)
        .build()
        .expect("live async Mailpit SMTP config");

    let async_subject = format!("axutils-live-async-{}", std::process::id());
    let async_client = AsyncEmailClient::new(async_config).expect("live async email client");
    let async_message = EmailMessage::html(
        vec!["receiver@axutils.test".to_owned()],
        &async_subject,
        "<p>hello from live async test</p>",
    )
    .expect("live async message");
    async_client
        .send(async_message)
        .await
        .expect("live async send");

    // 经 Mailpit HTTP API 回查两封邮件均已落入内存收件箱（无需引入额外 HTTP 依赖）。
    let mut stream = TcpStream::connect(("127.0.0.1", api_port)).expect("connect Mailpit API");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    write!(
        stream,
        "GET /api/v1/messages?limit=20 HTTP/1.1\r\nHost: 127.0.0.1:{api_port}\r\nConnection: close\r\n\r\n"
    )
    .expect("write Mailpit API request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read Mailpit API response");
    assert!(
        response.starts_with("HTTP/1.1 200") || response.starts_with("HTTP/1.0 200"),
        "unexpected Mailpit API status: {response}"
    );
    assert!(
        response.contains(&sync_subject),
        "Mailpit API missing sync subject {sync_subject}"
    );
    assert!(
        response.contains(&async_subject),
        "Mailpit API missing async subject {async_subject}"
    );
}

#[test]
fn v410_message_cc_many_bcc_many_and_reply_to_validation() {
    let msg = EmailMessage::builder()
        .to("a@example.com")
        .cc_many(vec![
            "c1@example.com".to_owned(),
            "c2@example.com".to_owned(),
        ])
        .bcc_many(vec!["b1@example.com".to_owned()])
        .reply_to("reply@example.com")
        .subject("hello")
        .text_body("body")
        .build()
        .unwrap();
    let dbg = format!("{msg:?}");
    assert!(dbg.contains("cc_count: 2"));
    assert!(dbg.contains("bcc_count: 1"));
    assert!(dbg.contains("has_reply_to: true"));
    assert!(!dbg.contains("reply@example.com"));

    // 非法 reply_to 含换行注入被拒绝。
    let err = EmailMessage::builder()
        .to("a@example.com")
        .reply_to("bad@example.com\r\nBcc: evil@example.com")
        .subject("s")
        .text_body("b")
        .build()
        .unwrap_err();
    assert!(matches!(
        err,
        EmailError::InvalidMessage { field: "reply_to" }
    ));
}

#[cfg(all(feature = "sync", feature = "async"))]
#[tokio::test]
async fn v410_sync_and_async_verify_connection_against_mock_smtp() {
    use tokio::task::spawn_blocking;

    let mock = SmtpMockServer::start(
        SmtpMockConfig::default()
            .security(SmtpSecurityMode::Plain)
            .expected_auth("alice", "s3cr3t"),
    );
    let sync_client = EmailClient::new(mock_config(
        mock.port(),
        EmailSecurity::Plain,
        "alice",
        "s3cr3t",
        2,
    ))
    .unwrap();
    spawn_blocking(move || sync_client.verify_connection())
        .await
        .unwrap()
        .unwrap();

    let async_client = AsyncEmailClient::new(mock_config(
        mock.port(),
        EmailSecurity::Plain,
        "alice",
        "s3cr3t",
        2,
    ))
    .unwrap();
    async_client.verify_connection().await.unwrap();
    // 验证二次调用能复用已回收的空闲连接。
    async_client.verify_connection().await.unwrap();
    // 探活不应发送任何邮件正文。
    assert!(mock.recorded_messages().is_empty());

    // 额外验证 reply_to 真正进入发送后的 MIME 头部。
    let msg = EmailMessage::builder()
        .to("to@example.com")
        .reply_to("reply@example.com")
        .subject("ReplyTo Check")
        .text_body("hello")
        .build()
        .unwrap();
    async_client.send(msg).await.unwrap();
    let recorded = mock.recorded_messages();
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0].data.contains("Reply-To: reply@example.com"));
}
