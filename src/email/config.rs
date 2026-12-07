//! SMTP 配置校验与不会回显账号信息的诊断。

use std::{fmt, net::IpAddr, str::FromStr, time::Duration};

use lettre::{Address, message::Mailbox};

use super::error::EmailError;

/// ASCII DNS 主机名的最大字节数，不包含末尾根域点。
const MAX_HOST_BYTES: usize = 253;
/// 用户名、密码和发件地址各自允许的最大 UTF-8 字节数。
const MAX_CREDENTIAL_BYTES: usize = 4 * 1024;
/// 发件显示名允许的最大 UTF-8 字节数。
const MAX_FROM_NAME_BYTES: usize = 512;
/// 未覆盖配置时，每次 SMTP 命令的等待预算。
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// 自定义 SMTP 命令预算的最小值。
const MIN_TIMEOUT: Duration = Duration::from_secs(1);
/// 自定义 SMTP 命令预算的最大值。
const MAX_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// SMTP 连接的强制 TLS 模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmailSecurity {
    /// 使用 SMTPS 包装 TLS，通常对应 465 端口。
    ImplicitTls,
    /// 先建立 SMTP 连接，再强制升级到 STARTTLS，通常对应 587 端口。
    StartTls,
}

/// 已校验的 SMTP 账号和发件人配置。
///
/// 使用 [`EmailConfig::new`] 创建后，可选地通过 builder 方法设置显示名和传输时限。字段
/// 私有且不会实现 `Clone`；配置被 [`crate::email::EmailClient::new`] 消费后，调用方不能再读取密码。
/// `host` 仅接受 ASCII DNS 主机名，不接受 SMTP URL、端口、路径或 IP 字面量。
pub struct EmailConfig {
    /// 已验证的 ASCII DNS 主机名；不接收 URL、端口或 IP 字面量。
    pub(super) host: String,
    /// 非零 SMTP TCP 端口；安全模式不会隐式覆盖此值。
    pub(super) port: u16,
    /// 强制 TLS 的连接模式，不允许降级为明文认证。
    pub(super) security: EmailSecurity,
    /// 非空认证用户名，最大 4 KiB，不含控制字符或首尾空白。
    pub(super) username: String,
    /// 原样保留的非空认证密码，最大 4 KiB，禁止回显。
    pub(super) password: String,
    /// 已由 Lettre 解析的发件地址，同时用于生成 envelope 和邮件头。
    pub(super) from: Address,
    /// 可选显示名；`None` 表示邮件头只使用发件地址。
    pub(super) from_name: Option<String>,
    /// 同步命令 I/O 或整次异步传输的等待预算，默认 30 秒，允许 1 秒至 5 分钟。
    pub(super) timeout: Duration,
}

impl EmailConfig {
    /// 创建并校验 SMTP 配置。
    ///
    /// `host` 必须是 ASCII DNS 主机名；`port` 不能为 `0`；用户名、密码和发件地址不能为空，
    /// 且账号相关字段最多 4 KiB。密码不会被 trim、转换或写入本 crate 的错误文本。默认
    /// 传输时限为 30 秒。该方法只做本地校验，不建立网络连接。
    ///
    /// # Errors
    ///
    /// 返回 [`EmailError::InvalidConfig`](crate::email::EmailError::InvalidConfig) 并指出固定字段名，
    /// 如果主机名、端口、用户名、密码或发件地址为空、超出上限或格式非法；主机名、用户名
    /// 和发件地址中的控制字符也会被拒绝。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::email::{EmailConfig, EmailError, EmailSecurity};
    ///
    /// # fn main() -> Result<(), EmailError> {
    /// let config = EmailConfig::new(
    ///     "smtp.example.com",
    ///     465,
    ///     EmailSecurity::ImplicitTls,
    ///     "sender@example.com",
    ///     "application-password",
    ///     "sender@example.com",
    /// )?;
    /// let _ = config;
    /// # Ok(())
    /// # }
    /// ```
    pub fn new(
        host: impl Into<String>,
        port: u16,
        security: EmailSecurity,
        username: impl Into<String>,
        password: impl Into<String>,
        from_email: impl Into<String>,
    ) -> Result<Self, EmailError> {
        // 先确认网络目标的语法与端口，不进行 DNS 查询或连接。
        let host = host.into();
        validate_host(&host)?;

        if port == 0 {
            return Err(EmailError::invalid_config("port"));
        }

        // 认证用户名限制格式；密码只限制非空和大小，保留调用方输入的精确字节。
        let username = username.into();
        validate_non_empty_bounded(&username, MAX_CREDENTIAL_BYTES, "username")?;
        if username.trim() != username || contains_control(&username) {
            return Err(EmailError::invalid_config("username"));
        }

        let password = password.into();
        validate_non_empty_bounded(&password, MAX_CREDENTIAL_BYTES, "password")?;

        // 发件地址独立校验，错误仅包含固定字段名而不传播解析器输入。
        let from_email = from_email.into();
        validate_non_empty_bounded(&from_email, MAX_CREDENTIAL_BYTES, "from_email")?;
        if from_email.trim() != from_email || contains_control(&from_email) {
            return Err(EmailError::invalid_config("from_email"));
        }
        let from =
            Address::from_str(&from_email).map_err(|_| EmailError::invalid_config("from_email"))?;

        Ok(Self {
            host,
            port,
            security,
            username,
            password,
            from,
            from_name: None,
            timeout: DEFAULT_TIMEOUT,
        })
    }

    /// 设置发件人的显示名并返回更新后的配置。
    ///
    /// 显示名最多 512 字节，不允许空字符串、首尾空白、NUL、换行或其他控制字符。显示名
    /// 只用于邮件头，不会改变 SMTP 登录用户名或发件地址。
    ///
    /// # Errors
    ///
    /// 如果显示名为空、超出 512 字节、包含首尾空白或控制字符，返回字段为 `from_name` 的
    /// [`EmailError::InvalidConfig`](crate::email::EmailError::InvalidConfig)。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::email::{EmailConfig, EmailError, EmailSecurity};
    ///
    /// # fn main() -> Result<(), EmailError> {
    /// let config = EmailConfig::new(
    ///     "smtp.example.com",
    ///     465,
    ///     EmailSecurity::ImplicitTls,
    ///     "sender@example.com",
    ///     "application-password",
    ///     "sender@example.com",
    /// )?
    /// .with_from_name("Axutils")?;
    /// let _ = config;
    /// # Ok(())
    /// # }
    /// ```
    pub fn with_from_name(mut self, from_name: impl Into<String>) -> Result<Self, EmailError> {
        // 显示名将进入邮件头，因此拒绝控制字符与含混的首尾空白。
        let from_name = from_name.into();
        if from_name.is_empty()
            || from_name.len() > MAX_FROM_NAME_BYTES
            || from_name.trim() != from_name
            || contains_control(&from_name)
        {
            return Err(EmailError::invalid_config("from_name"));
        }

        self.from_name = Some(from_name);
        Ok(self)
    }

    /// 设置 SMTP 等待时限并返回更新后的配置。
    ///
    /// 允许 1 秒到 5 分钟（含边界），默认 30 秒。同步发送按底层连接和命令 I/O 设置超时，
    /// 异步发送用同一预算限制从获取连接到收到最终 SMTP 响应的整个传输。两者均不自动重发邮件。
    ///
    /// # Errors
    ///
    /// 如果超时小于 1 秒或大于 5 分钟，返回字段为 `timeout` 的
    /// [`EmailError::InvalidConfig`](crate::email::EmailError::InvalidConfig)。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::email::{EmailConfig, EmailError, EmailSecurity};
    /// use std::time::Duration;
    ///
    /// # fn main() -> Result<(), EmailError> {
    /// let config = EmailConfig::new(
    ///     "smtp.example.com",
    ///     587,
    ///     EmailSecurity::StartTls,
    ///     "sender@example.com",
    ///     "application-password",
    ///     "sender@example.com",
    /// )?
    /// .with_timeout(Duration::from_secs(45))?;
    /// let _ = config;
    /// # Ok(())
    /// # }
    /// ```
    pub fn with_timeout(mut self, timeout: Duration) -> Result<Self, EmailError> {
        // 在构造 transport 前限制预算，避免零值或过大的底层等待时间。
        if !(MIN_TIMEOUT..=MAX_TIMEOUT).contains(&timeout) {
            return Err(EmailError::invalid_config("timeout"));
        }

        self.timeout = timeout;
        Ok(self)
    }

    /// 消费已校验配置并按值拆解发件 mailbox 与连接字段，避免初始化客户端时克隆身份和凭据。
    pub(super) fn into_parts(self) -> EmailConfigParts {
        EmailConfigParts {
            from: Mailbox::new(self.from_name, self.from),
            host: self.host,
            port: self.port,
            security: self.security,
            username: self.username,
            password: self.password,
            timeout: self.timeout,
        }
    }
}

/// 由已校验 [`EmailConfig`] 拆解出的拥有型发件身份与连接参数，仅供客户端装配消费。
pub(super) struct EmailConfigParts {
    /// 发件人 mailbox（含可选显示名）。
    pub(super) from: Mailbox,
    /// SMTP 服务器主机名。
    pub(super) host: String,
    /// SMTP 端口。
    pub(super) port: u16,
    /// 强制传输层安全模式。
    pub(super) security: EmailSecurity,
    /// SMTP 认证用户名。
    pub(super) username: String,
    /// SMTP 认证密码。
    pub(super) password: String,
    /// 单次发送与 I/O 等待时限。
    pub(super) timeout: Duration,
}

impl fmt::Debug for EmailConfig {
    /// 仅展示端口、安全模式和预算；账号、主机及身份信息统一脱敏。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmailConfig")
            .field("host", &"[REDACTED]")
            .field("port", &self.port)
            .field("security", &self.security)
            .field("username", &"[REDACTED]")
            .field("password", &"[REDACTED]")
            .field("from_email", &"[REDACTED]")
            .field("from_name", &"[REDACTED]")
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// 校验不带端口的 ASCII DNS 名称；只返回固定的 `host` 字段错误。
fn validate_host(host: &str) -> Result<(), EmailError> {
    // 空白和控制字符会被下方的 ASCII 字母/数字/连字符白名单必然拒绝，无需预先扫描。
    if host.is_empty() || host.len() > MAX_HOST_BYTES || host.parse::<IpAddr>().is_ok() {
        return Err(EmailError::invalid_config("host"));
    }

    let valid = host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    });

    if valid {
        Ok(())
    } else {
        Err(EmailError::invalid_config("host"))
    }
}

/// 对账号字段应用非空和字节预算，不改变输入，也不把输入写入错误。
fn validate_non_empty_bounded(
    value: &str,
    max_bytes: usize,
    field: &'static str,
) -> Result<(), EmailError> {
    if value.is_empty() {
        return Err(EmailError::invalid_config(field));
    }
    if value.len() > max_bytes {
        return Err(EmailError::invalid_config(field));
    }
    Ok(())
}

/// 检测 Unicode 控制字符，阻止配置值被解释为邮件头或协议分隔符。
fn contains_control(value: &str) -> bool {
    value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use std::{net::Ipv4Addr, time::Duration};

    use super::{EmailConfig, EmailSecurity, MAX_CREDENTIAL_BYTES, MAX_FROM_NAME_BYTES};
    use crate::email::EmailError;

    fn config() -> Result<EmailConfig, EmailError> {
        EmailConfig::new(
            "smtp.example.com",
            465,
            EmailSecurity::ImplicitTls,
            "sender@example.com",
            "secret-password",
            "sender@example.com",
        )
    }

    #[test]
    fn accepts_valid_security_modes_and_defaults() {
        assert!(config().is_ok());
        assert!(
            EmailConfig::new(
                "smtp.example.com",
                587,
                EmailSecurity::StartTls,
                "sender@example.com",
                "secret-password",
                "sender@example.com",
            )
            .is_ok()
        );

        let label = "a".repeat(63);
        let valid_max_host = format!("{label}.{label}.{label}.{}", "a".repeat(61));
        assert_eq!(valid_max_host.len(), 253);
        assert!(
            EmailConfig::new(
                valid_max_host,
                465,
                EmailSecurity::ImplicitTls,
                "sender@example.com",
                "secret-password",
                "sender@example.com",
            )
            .is_ok()
        );
    }

    #[test]
    fn rejects_empty_or_invalid_hosts() {
        let ipv4 = Ipv4Addr::new(192, 0, 2, 1).to_string();
        for host in [
            "",
            " smtp.example.com",
            "smtp.example.com ",
            "smtp.example.com:465",
            "smtp://smtp.example.com",
            "smtp.example.com/path",
            "smtp..example.com",
            "-smtp.example.com",
            "smtp-.example.com",
            ipv4.as_str(),
            "[2001:db8::1]",
        ] {
            let result = EmailConfig::new(
                host,
                465,
                EmailSecurity::ImplicitTls,
                "sender@example.com",
                "secret-password",
                "sender@example.com",
            );
            assert!(matches!(
                result,
                Err(EmailError::InvalidConfig { field: "host" })
            ));
        }

        let label = "a".repeat(63);
        let over_host = format!("{label}.{label}.{label}.{}", "a".repeat(62));
        assert_eq!(over_host.len(), 254);
        assert!(matches!(
            EmailConfig::new(
                over_host,
                465,
                EmailSecurity::ImplicitTls,
                "sender@example.com",
                "secret-password",
                "sender@example.com",
            ),
            Err(EmailError::InvalidConfig { field: "host" })
        ));

        let overlong_label = format!("{}.example.com", "a".repeat(64));
        assert!(matches!(
            EmailConfig::new(
                overlong_label,
                465,
                EmailSecurity::ImplicitTls,
                "sender@example.com",
                "secret-password",
                "sender@example.com",
            ),
            Err(EmailError::InvalidConfig { field: "host" })
        ));
    }

    #[test]
    fn rejects_invalid_scalar_fields_and_limits() {
        assert!(matches!(
            EmailConfig::new(
                "smtp.example.com",
                0,
                EmailSecurity::ImplicitTls,
                "sender@example.com",
                "secret-password",
                "sender@example.com",
            ),
            Err(EmailError::InvalidConfig { field: "port" })
        ));

        for username in [
            "",
            " sender@example.com",
            "sender@example.com\n",
            "sender\u{0085}@example.com",
        ] {
            let result = EmailConfig::new(
                "smtp.example.com",
                465,
                EmailSecurity::ImplicitTls,
                username,
                "secret-password",
                "sender@example.com",
            );
            assert!(matches!(
                result,
                Err(EmailError::InvalidConfig { field: "username" })
            ));
        }

        for (password, from_email, field) in [
            ("", "sender@example.com", "password"),
            ("secret-password", "", "from_email"),
        ] {
            let result = EmailConfig::new(
                "smtp.example.com",
                465,
                EmailSecurity::ImplicitTls,
                "sender@example.com",
                password,
                from_email,
            );
            assert!(
                matches!(result, Err(EmailError::InvalidConfig { field: actual }) if actual == field)
            );
        }

        let long_value = "x".repeat(MAX_CREDENTIAL_BYTES + 1);
        for (username, password, from_email, field) in [
            (
                long_value.as_str(),
                "secret-password",
                "sender@example.com",
                "username",
            ),
            (
                "sender@example.com",
                long_value.as_str(),
                "sender@example.com",
                "password",
            ),
            (
                "sender@example.com",
                "secret-password",
                long_value.as_str(),
                "from_email",
            ),
        ] {
            let result = EmailConfig::new(
                "smtp.example.com",
                465,
                EmailSecurity::ImplicitTls,
                username,
                password,
                from_email,
            );
            assert!(
                matches!(result, Err(EmailError::InvalidConfig { field: actual }) if actual == field)
            );
        }

        let max_username = "u".repeat(MAX_CREDENTIAL_BYTES);
        let max_password = "p".repeat(MAX_CREDENTIAL_BYTES);
        assert!(
            EmailConfig::new(
                "smtp.example.com",
                465,
                EmailSecurity::ImplicitTls,
                max_username,
                max_password,
                "sender@example.com",
            )
            .is_ok()
        );

        assert!(matches!(
            EmailConfig::new(
                "smtp.example.com",
                465,
                EmailSecurity::ImplicitTls,
                "sender@example.com",
                "secret-password",
                "sender\n@example.com",
            ),
            Err(EmailError::InvalidConfig {
                field: "from_email"
            })
        ));
        assert!(matches!(
            EmailConfig::new(
                "smtp.example.com",
                465,
                EmailSecurity::ImplicitTls,
                "sender@example.com",
                "secret-password",
                "not-an-email",
            ),
            Err(EmailError::InvalidConfig {
                field: "from_email"
            })
        ));
    }

    #[test]
    fn validates_display_name_and_timeout_boundaries() {
        assert!(
            config()
                .unwrap_or_else(|_| unreachable!())
                .with_from_name("Axutils")
                .is_ok()
        );
        for name in [
            "",
            " Axutils",
            "Axutils ",
            "Ax\nutils",
            "Ax\0utils",
            "Ax\u{0085}utils",
        ] {
            assert!(matches!(
                config()
                    .unwrap_or_else(|_| unreachable!())
                    .with_from_name(name),
                Err(EmailError::InvalidConfig { field: "from_name" })
            ));
        }

        let long_name = "x".repeat(MAX_FROM_NAME_BYTES + 1);
        assert!(matches!(
            config()
                .unwrap_or_else(|_| unreachable!())
                .with_from_name(long_name),
            Err(EmailError::InvalidConfig { field: "from_name" })
        ));
        assert!(
            config()
                .unwrap_or_else(|_| unreachable!())
                .with_from_name("x".repeat(MAX_FROM_NAME_BYTES))
                .is_ok()
        );

        assert!(
            config()
                .unwrap_or_else(|_| unreachable!())
                .with_timeout(Duration::from_secs(1))
                .is_ok()
        );
        assert!(
            config()
                .unwrap_or_else(|_| unreachable!())
                .with_timeout(Duration::from_secs(300))
                .is_ok()
        );
        assert!(matches!(
            config()
                .unwrap_or_else(|_| unreachable!())
                .with_timeout(Duration::from_millis(999)),
            Err(EmailError::InvalidConfig { field: "timeout" })
        ));
        assert!(matches!(
            config()
                .unwrap_or_else(|_| unreachable!())
                .with_timeout(Duration::from_secs(301)),
            Err(EmailError::InvalidConfig { field: "timeout" })
        ));
    }

    #[test]
    fn debug_redacts_all_sensitive_configuration_fields() {
        let config = config()
            .unwrap_or_else(|_| unreachable!())
            .with_from_name("Sensitive Display Name")
            .unwrap_or_else(|_| unreachable!());
        let debug = format!("{config:?}");
        for value in [
            "smtp.example.com",
            "sender@example.com",
            "secret-password",
            "Sensitive Display Name",
        ] {
            assert!(!debug.contains(value));
        }
        assert!(debug.contains("[REDACTED]"));
    }
}
