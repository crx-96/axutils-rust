//! 异步 SMTP 客户端（内置 `Semaphore` 有界并发连接池与空闲连接回收）。

use std::{
    collections::VecDeque,
    fmt,
    sync::{Arc, Mutex, PoisonError, Weak},
    time::Duration,
};

use axutils_core::telemetry::{maybe_start_timer, record_operation_event};
use lettre::{
    Message,
    message::Mailbox,
    transport::smtp::{
        authentication::{Credentials, DEFAULT_MECHANISMS},
        client::{AsyncSmtpConnection, TlsParameters},
        commands::Noop,
        extension::ClientId,
    },
};
use tokio::{
    runtime::Handle,
    sync::Semaphore,
    task::JoinHandle,
    time::{self, Instant},
};

use crate::{
    EmailConfig, EmailError, EmailMessage, EmailSecurity, EmailTransportErrorKind,
    config::EmailConfigParts, require_completion,
};

/// 异步 SMTP 邮件客户端内部共享状态。
struct Inner {
    /// 固定发件人 mailbox。
    from: Mailbox,
    /// SMTP 服务器主机名。
    host: String,
    /// SMTP 端口。
    port: u16,
    /// 传输层安全模式。
    security: EmailSecurity,
    /// TLS 验证参数（`Plain` 模式下为 `None`）。
    tls: Option<TlsParameters>,
    /// 可选认证凭据（仅在完成加密升级或明确 `Plain` 模式下发送）。
    credentials: Option<Credentials>,
    /// 从获取并发许可至收到 `DATA` 最终回复的总等待预算。
    timeout: Duration,
    /// 空闲连接最大保留数。
    max_connections: usize,
    /// 空闲连接回收时长。
    idle_timeout: Duration,
    /// 严格限制同时建连、TLS 握手与在途发送数量的有界信号量。
    permits: Arc<Semaphore>,
    /// 空闲已认证连接池（仅在借出/归还/过期时持锁）。
    idle: Arc<Mutex<IdlePool>>,
}

/// 按到期时间升序排列的空闲异步 SMTP 连接池。
#[derive(Default)]
struct IdlePool {
    /// 队首最早过期，队尾最近使用（LIFO 复用热点连接）。
    entries: VecDeque<(Instant, AsyncSmtpConnection)>,
    /// 所有空闲连接共享的单一定时回收任务；客户端析构时直接取消。
    cleanup: Option<JoinHandle<()>>,
}

impl IdlePool {
    /// 持续睡眠到最早到期时间，并在释放锁后集中析构已过期连接。
    async fn expire(pool: Weak<Mutex<Self>>, mut deadline: Instant) {
        loop {
            time::sleep_until(deadline).await;
            let Some(pool) = pool.upgrade() else { return };
            let mut expired = Vec::new();
            let next_deadline = {
                let mut guard = pool.lock().unwrap_or_else(PoisonError::into_inner);
                let now = Instant::now();
                while guard
                    .entries
                    .front()
                    .is_some_and(|(expires, _)| *expires <= now)
                {
                    if let Some((_, conn)) = guard.entries.pop_front() {
                        expired.push(conn);
                    }
                }
                if let Some((expires, _)) = guard.entries.front() {
                    Some(*expires)
                } else {
                    guard.cleanup = None;
                    None
                }
            };
            drop(expired);
            let Some(next) = next_deadline else { return };
            deadline = next;
        }
    }
}

impl Drop for IdlePool {
    /// 仅取消后台回收任务并直接丢弃空闲连接，不依赖 Tokio runtime 存活。
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            cleanup.abort();
        }
    }
}

/// 可克隆、线程安全的异步 SMTP 邮件客户端。
///
/// 本类型与同步 [`crate::EmailClient`] 完全正交，方法名不包含 `_async` 后缀。每次
/// [`Self::send`] 会先申请 [`Semaphore`] 许可，确保任何时刻的并发活跃连接与 TLS 握手数
/// 严格不超过 `config.max_connections()`。
#[derive(Clone)]
pub struct AsyncEmailClient {
    /// 共享的连接参数、有界并发信号量与空闲连接池。
    inner: Arc<Inner>,
}

impl fmt::Debug for AsyncEmailClient {
    /// 仅输出脱敏摘要与连接上限，不回显账号、发件地址或主机名。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AsyncEmailClient")
            .field("security", &self.inner.security)
            .field("max_connections", &self.inner.max_connections)
            .finish_non_exhaustive()
    }
}

impl AsyncEmailClient {
    /// 消费已校验配置并创建异步 SMTP 客户端（构造阶段不访问网络或要求 Tokio runtime）。
    pub fn new(config: EmailConfig) -> Result<Self, EmailError> {
        let started = maybe_start_timer!("axutils::email");
        let result = Self::build_inner(config);
        record_operation_event!("axutils::email", "async_client_init", &result, started);
        result
    }

    /// 内部装配逻辑：按安全模式准备 TLS 参数，并初始化 `Semaphore(max_connections)`。
    fn build_inner(config: EmailConfig) -> Result<Self, EmailError> {
        let tls = match config.security() {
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

        let credentials =
            credentials.map(|(username, password)| Credentials::new(username, password));

        Ok(Self {
            inner: Arc::new(Inner {
                from,
                host,
                port,
                security,
                tls,
                credentials,
                timeout,
                max_connections,
                idle_timeout,
                permits: Arc::new(Semaphore::new(max_connections)),
                idle: Arc::default(),
            }),
        })
    }

    /// 在调用方当前 Tokio runtime 中异步发送一封邮件（无 `_async` 后缀）。
    ///
    /// 从获取并发许可、借用/新建连接、执行认证到收到 `DATA` 的 2xx 最终回复全程受
    /// `timeout` 限制。只有确认收到最终 2xx 回复的连接才会归还空闲池。
    pub async fn send(&self, message: EmailMessage) -> Result<(), EmailError> {
        if Handle::try_current().is_err() {
            return Err(EmailError::Transport(EmailTransportErrorKind::Client));
        }
        let started = maybe_start_timer!("axutils::email");
        let result = match message.into_lettre_from(&self.inner.from) {
            Ok(built) => self.inner.send_built(built).await,
            Err(error) => Err(error),
        };
        record_operation_event!("axutils::email", "send_async", &result, started);
        result
    }

    /// 在调用方当前 Tokio runtime 中异步探测 SMTP 连通性、TLS/STARTTLS 与认证凭据有效性。
    ///
    /// 复用有界并发许可、超时预算与空闲连接池（校验通过的连接会归还空闲池供后续复用）。
    pub async fn verify_connection(&self) -> Result<(), EmailError> {
        if Handle::try_current().is_err() {
            return Err(EmailError::Transport(EmailTransportErrorKind::Client));
        }
        let started = maybe_start_timer!("axutils::email");
        let result = self.inner.verify_connection().await;
        record_operation_event!("axutils::email", "verify_async", &result, started);
        result
    }
}

impl Inner {
    /// 在并发许可与整体超时预算内执行单次异步发送。
    async fn send_built(&self, message: Message) -> Result<(), EmailError> {
        time::timeout(self.timeout, async {
            // 持有信号量许可直至本次连接完成归还或释放，防止突发并发触发 TLS 握手风暴。
            let _permit = self
                .permits
                .acquire()
                .await
                .map_err(|_| EmailError::Transport(EmailTransportErrorKind::Shutdown))?;
            let raw = message.formatted();
            let mut conn = self.checkout().await?;
            let reply = conn
                .send(message.envelope(), &raw)
                .await
                .map_err(|error| EmailError::from_smtp(&error))?;
            require_completion(&reply)?;
            self.recycle(conn);
            Ok(())
        })
        .await
        .map_err(|_| EmailError::Transport(EmailTransportErrorKind::Timeout))?
    }

    /// 在并发许可与超时预算内建立或复用连接并执行探活，成功后归还空闲池。
    async fn verify_connection(&self) -> Result<(), EmailError> {
        time::timeout(self.timeout, async {
            let _permit = self
                .permits
                .acquire()
                .await
                .map_err(|_| EmailError::Transport(EmailTransportErrorKind::Shutdown))?;
            let mut conn = self.checkout().await?;
            let reply = conn
                .command(Noop)
                .await
                .map_err(|error| EmailError::from_smtp(&error))?;
            require_completion(&reply)?;
            self.recycle(conn);
            Ok(())
        })
        .await
        .map_err(|_| EmailError::Transport(EmailTransportErrorKind::Timeout))?
    }

    /// 优先从空闲池借出未过期且 `NOOP` 探活成功的连接；否则按配置建立新连接。
    async fn checkout(&self) -> Result<AsyncSmtpConnection, EmailError> {
        loop {
            let entry = self
                .idle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entries
                .pop_back();
            let Some((expires, mut conn)) = entry else {
                break;
            };
            if expires > Instant::now()
                && conn
                    .command(Noop)
                    .await
                    .is_ok_and(|reply| require_completion(&reply).is_ok())
            {
                return Ok(conn);
            }
        }
        self.connect().await
    }

    /// 建立 TCP/TLS 连接并按需执行 `STARTTLS` 升级与 `AUTH` 登录。
    async fn connect(&self) -> Result<AsyncSmtpConnection, EmailError> {
        let hello = ClientId::default();
        let implicit_tls = match (self.security, &self.tls) {
            (EmailSecurity::ImplicitTls, Some(tls)) => Some(tls.clone()),
            _ => None,
        };
        let mut conn = AsyncSmtpConnection::connect_tokio1(
            (self.host.as_str(), self.port),
            Some(self.timeout),
            &hello,
            implicit_tls,
            None,
        )
        .await
        .map_err(|error| EmailError::from_smtp(&error))?;

        if self.security == EmailSecurity::StartTls {
            let tls = self
                .tls
                .clone()
                .ok_or(EmailError::Transport(EmailTransportErrorKind::Client))?;
            conn.starttls(tls, &hello)
                .await
                .map_err(|error| EmailError::from_smtp(&error))?;
        }

        if let Some(credentials) = &self.credentials {
            let reply = conn
                .auth(DEFAULT_MECHANISMS, credentials)
                .await
                .map_err(|error| EmailError::from_smtp(&error))?;
            require_completion(&reply)?;
        }

        Ok(conn)
    }

    /// 在容量上限内归还健康连接，并确保空闲回收定时任务已启动。
    fn recycle(&self, conn: AsyncSmtpConnection) {
        let mut overflow = Some(conn);
        {
            let mut pool = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
            if pool.entries.len() < self.max_connections {
                let expires = Instant::now() + self.idle_timeout;
                if let Some(conn) = overflow.take() {
                    pool.entries.push_back((expires, conn));
                }
                if pool.cleanup.is_none() {
                    pool.cleanup = Some(tokio::spawn(IdlePool::expire(
                        Arc::downgrade(&self.idle),
                        expires,
                    )));
                }
            }
        }
        // 超额连接在池锁外释放，避免 socket 关闭阻塞并发 checkout/recycle。
        drop(overflow);
    }
}
