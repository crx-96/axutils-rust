//! 同步 SMTP 客户端（正交独立类型，基于 `lettre/pool` 连接池）。

use std::{fmt, sync::Arc};

use axutils_core::telemetry::{maybe_start_timer, record_operation_event};
use lettre::{
    SmtpTransport, Transport,
    message::Mailbox,
    transport::smtp::{PoolConfig, authentication::Credentials, client::Tls},
};

use crate::{
    EmailConfig, EmailError, EmailMessage, EmailSecurity, EmailTransportErrorKind,
    config::EmailConfigParts, require_completion,
};

/// 同步 SMTP 邮件客户端内部共享状态。
struct Inner {
    /// 固定发件人 mailbox。
    from: Mailbox,
    /// `lettre` 同步连接池传输器（内部已通过 `Arc` 共享连接池）。
    transport: SmtpTransport,
}

/// 可克隆、线程安全的同步 SMTP 邮件客户端。
///
/// 构造阶段仅准备 TLS 参数与连接池配置，不发起网络 I/O；`send` 方法会阻塞当前线程，
/// 异步服务应改用启用 `async` feature 后导出的 [`crate::AsyncEmailClient`]。
#[derive(Clone)]
pub struct EmailClient {
    /// 共享的发件人与同步连接池状态。
    inner: Arc<Inner>,
}

impl fmt::Debug for EmailClient {
    /// 仅输出脱敏结构体摘要，不暴露账号、发件地址或主机名。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmailClient")
            .finish_non_exhaustive()
    }
}

impl EmailClient {
    /// 消费已校验配置并创建同步 SMTP 客户端（构造期间不建立网络连接）。
    pub fn new(config: EmailConfig) -> Result<Self, EmailError> {
        let started = maybe_start_timer!("axutils::email");
        let result = Self::build_inner(config);
        record_operation_event!("axutils::email", "client_init", &result, started);
        result
    }

    /// 内部装配逻辑：先按需构造 TLS 参数，再按值移交凭据给 `lettre` 避免明文副本。
    fn build_inner(config: EmailConfig) -> Result<Self, EmailError> {
        let tls_params = match config.security() {
            EmailSecurity::Plain => None,
            EmailSecurity::ImplicitTls | EmailSecurity::StartTls => {
                Some(config.build_tls_parameters()?)
            }
        };

        let EmailConfigParts {
            host,
            port,
            security,
            credentials,
            from,
            timeout,
            max_connections,
            idle_timeout,
        } = config.into_parts();

        let tls = match (security, tls_params) {
            (EmailSecurity::ImplicitTls, Some(params)) => Tls::Wrapper(params),
            (EmailSecurity::StartTls, Some(params)) => Tls::Required(params),
            _ => Tls::None,
        };

        let mut builder = SmtpTransport::builder_dangerous(&host)
            .tls(tls)
            .port(port)
            .timeout(Some(timeout))
            .pool_config(
                PoolConfig::new()
                    .max_size(max_connections.min(u32::MAX as usize) as u32)
                    .idle_timeout(idle_timeout),
            );

        if let Some((username, password)) = credentials {
            builder = builder.credentials(Credentials::new(username, password));
        }

        Ok(Self {
            inner: Arc::new(Inner {
                from,
                transport: builder.build(),
            }),
        })
    }

    /// 同步发送一封已校验邮件；仅收到 SMTP 2xx 正向完成回复时返回 `Ok(())`。
    pub fn send(&self, message: EmailMessage) -> Result<(), EmailError> {
        let started = maybe_start_timer!("axutils::email");
        let result = message.into_lettre_from(&self.inner.from).and_then(|msg| {
            let reply = self
                .inner
                .transport
                .send(&msg)
                .map_err(|error| EmailError::from_sync_smtp(&error))?;
            require_completion(&reply)
        });
        record_operation_event!("axutils::email", "send_sync", &result, started);
        result
    }

    /// 同步探测 SMTP 连通性与凭据有效性（无需发送真实测试邮件）。
    ///
    /// 适用于配置保存校验与启动期健康检查。
    pub fn verify_connection(&self) -> Result<(), EmailError> {
        let started = maybe_start_timer!("axutils::email");
        let result = match self.inner.transport.test_connection() {
            Ok(true) => Ok(()),
            Ok(false) => Err(EmailError::Transport(EmailTransportErrorKind::SmtpResponse)),
            Err(error) => Err(EmailError::from_sync_smtp(&error)),
        };
        record_operation_event!("axutils::email", "verify_sync", &result, started);
        result
    }
}
