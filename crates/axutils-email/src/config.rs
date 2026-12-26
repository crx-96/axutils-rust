//! SMTP 连接安全模式、Builder 配置与凭据零化封装。

#[cfg(any(feature = "sync", feature = "async"))]
use std::mem;
use std::{fmt, time::Duration};

use axutils_core::secret::{REDACTED_PLACEHOLDER, Zeroizing};
use lettre::message::Mailbox;
#[cfg(any(feature = "sync", feature = "async"))]
use lettre::transport::smtp::client::{Certificate, TlsParameters};

use crate::{
    EmailError,
    address::{
        MAX_CREDENTIAL_BYTES, contains_control, parse_from_address, validate_from_name,
        validate_host, validate_non_empty_bounded,
    },
};

/// 默认 SMTP 操作等待预算。
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// 允许配置的最小 SMTP 等待预算。
const MIN_TIMEOUT: Duration = Duration::from_secs(1);
/// 允许配置的最大 SMTP 等待预算。
const MAX_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// 默认最大并发/空闲连接数。
const DEFAULT_MAX_CONNECTIONS: usize = 10;
/// 允许配置的最大并发/空闲连接数上限。
const MAX_CONNECTIONS_LIMIT: usize = 256;
/// 默认空闲连接回收期限。
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// 允许配置的最小空闲连接回收期限。
const MIN_IDLE_TIMEOUT: Duration = Duration::from_secs(1);
/// 允许配置的最大空闲连接回收期限。
const MAX_IDLE_TIMEOUT: Duration = Duration::from_secs(600);
/// 自定义根 CA 证书 PEM 允许的最大字节数（1 MiB）。
const MAX_TLS_CA_PEM_BYTES: usize = 1024 * 1024;

/// SMTP 连接安全模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum EmailSecurity {
    /// 建连即使用 TLS（SMTPS），通常对应 465 端口。
    #[default]
    ImplicitTls,
    /// 先明文问候再强制升级到 STARTTLS，通常对应 587 端口。
    StartTls,
    /// 纯明文 SMTP（无加密）；仅建议用于受控内网中继或本地回环测试。
    Plain,
}

/// 已通过校验的 SMTP 客户端配置。
///
/// 本类型不实现 `Clone` 以减少明文凭据在内存中的副本；密码字段使用 [`Zeroizing<String>`]
/// 存储并在析构时自动擦除。[`fmt::Debug`] 对主机名、账号、密码、发件人与自定义 CA 全部脱敏。
pub struct EmailConfig {
    /// 已校验的 ASCII DNS 主机名。
    #[cfg_attr(not(any(feature = "sync", feature = "async")), allow(dead_code))]
    host: String,
    /// 非零 SMTP 端口。
    port: u16,
    /// 传输层安全模式。
    security: EmailSecurity,
    /// 可选认证用户名（与 `password` 成对出现）。
    username: Option<String>,
    /// 可选认证密码（使用 `Zeroizing` 在析构时擦除堆内存）。
    #[cfg_attr(not(any(feature = "sync", feature = "async")), allow(dead_code))]
    password: Option<Zeroizing<String>>,
    /// 已解析的固定发件人 mailbox。
    #[cfg_attr(not(any(feature = "sync", feature = "async")), allow(dead_code))]
    from: Mailbox,
    /// 单次发送与 I/O 等待预算。
    timeout: Duration,
    /// 同步连接池或异步并发 `Semaphore` 上限。
    max_connections: usize,
    /// 空闲连接最长保留时长。
    idle_timeout: Duration,
    /// 可选的额外受信任根 CA 证书（PEM 字节），用于私有 relay 或本地回环测试。
    tls_ca_pem: Option<Vec<u8>>,
}

impl EmailConfig {
    /// 创建 [`EmailConfigBuilder`] 开始链式配置。
    #[must_use]
    pub fn builder() -> EmailConfigBuilder {
        EmailConfigBuilder::default()
    }

    /// 便捷构造函数：按旧版核心参数快速构建配置（默认 `timeout = 30s`、`max_connections = 10`）。
    pub fn new(
        host: impl Into<String>,
        port: u16,
        security: EmailSecurity,
        username: impl Into<String>,
        password: impl Into<String>,
        from_email: impl Into<String>,
    ) -> Result<Self, EmailError> {
        Self::builder()
            .host(host)
            .port(port)
            .security(security)
            .credentials(username, password)
            .from_email(from_email)
            .build()
    }

    /// 按当前配置与可选自定义 CA 构造 `lettre` 的 `TlsParameters`。
    #[cfg(any(feature = "sync", feature = "async"))]
    pub(crate) fn build_tls_parameters(&self) -> Result<TlsParameters, EmailError> {
        let mut builder = TlsParameters::builder(self.host.clone());
        if let Some(ca_pem) = &self.tls_ca_pem {
            let cert =
                Certificate::from_pem(ca_pem).map_err(|_| EmailError::invalid_config("tls_ca"))?;
            builder = builder.add_root_certificate(cert);
        }
        builder
            .build()
            .map_err(|error| EmailError::from_smtp(&error))
    }

    /// 消费已校验配置并按值拆解内部字段，避免构造客户端时多余克隆明文凭据。
    #[cfg(any(feature = "sync", feature = "async"))]
    pub(crate) fn into_parts(mut self) -> EmailConfigParts {
        let credentials = match (self.username.take(), self.password.take()) {
            (Some(username), Some(mut password)) => {
                // 使用 mem::take 将密码字符串所有权直接移出 Zeroizing 包装，避免多余明文拷贝。
                let raw_password = mem::take(&mut *password);
                Some((username, raw_password))
            }
            _ => None,
        };
        EmailConfigParts {
            host: self.host,
            port: self.port,
            security: self.security,
            credentials,
            from: self.from,
            timeout: self.timeout,
            max_connections: self.max_connections,
            idle_timeout: self.idle_timeout,
        }
    }

    /// 返回当前配置的传输端口。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 返回当前配置的传输层安全模式。
    pub fn security(&self) -> EmailSecurity {
        self.security
    }

    /// 返回当前配置的等待时限。
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// 返回当前配置的最大并发/空闲连接数。
    pub fn max_connections(&self) -> usize {
        self.max_connections
    }

    /// 返回当前配置的空闲连接回收期限。
    pub fn idle_timeout(&self) -> Duration {
        self.idle_timeout
    }
}

/// 由 [`EmailConfig`] 按值拆解出的内部装配参数。
#[cfg(any(feature = "sync", feature = "async"))]
pub(crate) struct EmailConfigParts {
    /// SMTP 主机名。
    pub(crate) host: String,
    /// SMTP 端口。
    pub(crate) port: u16,
    /// 安全模式。
    pub(crate) security: EmailSecurity,
    /// 可选认证凭据 `(username, password)`。
    pub(crate) credentials: Option<(String, String)>,
    /// 固定发件 mailbox。
    pub(crate) from: Mailbox,
    /// 单次发送等待预算。
    pub(crate) timeout: Duration,
    /// 最大连接数 / 异步并发许可上限。
    pub(crate) max_connections: usize,
    /// 空闲连接过期时长。
    pub(crate) idle_timeout: Duration,
}

impl fmt::Debug for EmailConfig {
    /// 对主机名、账号、密码、发件邮箱与 CA 证书统一脱敏，仅输出非敏感数值与模式。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmailConfig")
            .field("host", &REDACTED_PLACEHOLDER)
            .field("port", &self.port)
            .field("security", &self.security)
            .field("has_credentials", &self.username.is_some())
            .field("username", &REDACTED_PLACEHOLDER)
            .field("password", &REDACTED_PLACEHOLDER)
            .field("from", &REDACTED_PLACEHOLDER)
            .field("timeout", &self.timeout)
            .field("max_connections", &self.max_connections)
            .field("idle_timeout", &self.idle_timeout)
            .field("has_custom_tls_ca", &self.tls_ca_pem.is_some())
            .finish()
    }
}

/// [`EmailConfig`] 的链式构建器。
///
/// 构造过程仅收集参数；所有格式与边界校验统一在 [`Self::build`] 中执行。
pub struct EmailConfigBuilder {
    /// SMTP 主机名。
    host: Option<String>,
    /// SMTP 端口。
    port: Option<u16>,
    /// 安全模式。
    security: EmailSecurity,
    /// 认证用户名。
    username: Option<String>,
    /// 认证密码（立即以 `Zeroizing` 托管）。
    password: Option<Zeroizing<String>>,
    /// 发件人纯邮箱地址。
    from_email: Option<String>,
    /// 可选发件显示名。
    from_name: Option<String>,
    /// 等待预算。
    timeout: Duration,
    /// 最大并发/空闲连接数。
    max_connections: usize,
    /// 空闲连接过期时长。
    idle_timeout: Duration,
    /// 可选额外受信任根 CA PEM。
    tls_ca_pem: Option<Vec<u8>>,
}

impl Default for EmailConfigBuilder {
    /// 默认使用 `ImplicitTls`、30 秒超时、最多 10 连接与 60 秒空闲回收。
    fn default() -> Self {
        Self {
            host: None,
            port: None,
            security: EmailSecurity::ImplicitTls,
            username: None,
            password: None,
            from_email: None,
            from_name: None,
            timeout: DEFAULT_TIMEOUT,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            tls_ca_pem: None,
        }
    }
}

impl fmt::Debug for EmailConfigBuilder {
    /// 对所有潜在敏感字段统一脱敏。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmailConfigBuilder")
            .field("host", &REDACTED_PLACEHOLDER)
            .field("port", &self.port)
            .field("security", &self.security)
            .field("has_credentials", &self.username.is_some())
            .field("timeout", &self.timeout)
            .field("max_connections", &self.max_connections)
            .field("idle_timeout", &self.idle_timeout)
            .field("has_custom_tls_ca", &self.tls_ca_pem.is_some())
            .finish()
    }
}

impl EmailConfigBuilder {
    /// 设置 SMTP ASCII DNS 主机名。
    #[must_use]
    pub fn host(mut self, host: impl Into<String>) -> Self {
        self.host = Some(host.into());
        self
    }

    /// 设置非零 SMTP TCP 端口。
    #[must_use]
    pub fn port(mut self, port: u16) -> Self {
        self.port = Some(port);
        self
    }

    /// 设置传输层安全模式。
    #[must_use]
    pub fn security(mut self, security: EmailSecurity) -> Self {
        self.security = security;
        self
    }

    /// 设置成对的 SMTP 认证用户名与密码（密码立即由 `Zeroizing` 托管）。
    #[must_use]
    pub fn credentials(mut self, username: impl Into<String>, password: impl Into<String>) -> Self {
        self.username = Some(username.into());
        self.password = Some(Zeroizing::new(password.into()));
        self
    }

    /// 设置发件人纯邮箱地址。
    #[must_use]
    pub fn from_email(mut self, from_email: impl Into<String>) -> Self {
        self.from_email = Some(from_email.into());
        self
    }

    /// 设置可选的发件人显示名。
    #[must_use]
    pub fn from_name(mut self, from_name: impl Into<String>) -> Self {
        self.from_name = Some(from_name.into());
        self
    }

    /// 设置单次发送与 I/O 等待时限（范围 `1s..=300s`）。
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// 设置最大并发/空闲连接上限（范围 `1..=256`）。
    #[must_use]
    pub fn max_connections(mut self, max_connections: usize) -> Self {
        self.max_connections = max_connections;
        self
    }

    /// 设置空闲连接最长保留时长（范围 `1s..=600s`）。
    #[must_use]
    pub fn idle_timeout(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    /// 追加受信任的自定义根 CA 证书（PEM 字节），用于私有 relay 或本地回环 TLS 测试。
    #[must_use]
    pub fn tls_ca_pem(mut self, ca_pem: impl Into<Vec<u8>>) -> Self {
        self.tls_ca_pem = Some(ca_pem.into());
        self
    }

    /// 校验全部字段并构造不可变的 [`EmailConfig`]。
    pub fn build(self) -> Result<EmailConfig, EmailError> {
        let host = self.host.ok_or(EmailError::invalid_config("host"))?;
        validate_host(&host)?;

        let port = self.port.ok_or(EmailError::invalid_config("port"))?;
        if port == 0 {
            return Err(EmailError::invalid_config("port"));
        }

        let (username, password) = match (self.username, self.password) {
            (Some(username), Some(password)) => {
                validate_non_empty_bounded(&username, MAX_CREDENTIAL_BYTES, "username")?;
                if username.trim() != username || contains_control(&username) {
                    return Err(EmailError::invalid_config("username"));
                }
                validate_non_empty_bounded(&password, MAX_CREDENTIAL_BYTES, "password")?;
                (Some(username), Some(password))
            }
            (None, None) => (None, None),
            _ => return Err(EmailError::invalid_config("credentials")),
        };

        let from_email = self
            .from_email
            .ok_or(EmailError::invalid_config("from_email"))?;
        let from_addr = parse_from_address(&from_email)?;

        if let Some(name) = &self.from_name {
            validate_from_name(name)?;
        }

        if !(MIN_TIMEOUT..=MAX_TIMEOUT).contains(&self.timeout) {
            return Err(EmailError::invalid_config("timeout"));
        }
        if !(1..=MAX_CONNECTIONS_LIMIT).contains(&self.max_connections) {
            return Err(EmailError::invalid_config("max_connections"));
        }
        if !(MIN_IDLE_TIMEOUT..=MAX_IDLE_TIMEOUT).contains(&self.idle_timeout) {
            return Err(EmailError::invalid_config("idle_timeout"));
        }
        if self
            .tls_ca_pem
            .as_ref()
            .is_some_and(|pem| pem.is_empty() || pem.len() > MAX_TLS_CA_PEM_BYTES)
        {
            return Err(EmailError::invalid_config("tls_ca"));
        }

        Ok(EmailConfig {
            host,
            port,
            security: self.security,
            username,
            password,
            from: Mailbox::new(self.from_name, from_addr),
            timeout: self.timeout,
            max_connections: self.max_connections,
            idle_timeout: self.idle_timeout,
            tls_ca_pem: self.tls_ca_pem,
        })
    }
}
