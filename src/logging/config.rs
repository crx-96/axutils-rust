//! 日志级别、输出目标、轮转策略与过滤配置。

use std::{
    error::Error as StdError,
    fmt, io,
    path::{Path, PathBuf},
};

use tracing_appender::rolling::{RollingFileAppender, Rotation};

use super::LogError;

/// 日志级别过滤器。
///
/// # Examples
///
/// ```
/// use axutils::logging::LogLevel;
///
/// let level = LogLevel::Info;
/// assert_eq!(level, LogLevel::default());
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum LogLevel {
    /// 最详细的诊断事件。
    Trace,
    /// 调试事件。
    Debug,
    /// 常规运行信息，默认级别。
    #[default]
    Info,
    /// 可恢复问题或重试事件。
    Warn,
    /// 需要关注的失败事件。
    Error,
}

impl LogLevel {
    /// 将日志级别转换为 `EnvFilter` 使用的指令字符串。
    pub(crate) fn as_directive(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// 日志文件的切分策略。
///
/// # Examples
///
/// ```
/// use axutils::logging::LogRotation;
///
/// assert_eq!(LogRotation::default(), LogRotation::Daily);
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum LogRotation {
    /// 不切分，始终写入传入的精确文件名。
    Never,
    /// 每分钟切分。
    Minutely,
    /// 每小时切分。
    Hourly,
    /// 每天切分，也是 [`LogFileConfig::new`] 的默认策略。
    #[default]
    Daily,
}

/// 日志文件输出配置。
///
/// `path` 是逻辑文件路径：父目录会在初始化时创建，文件名会作为
/// `tracing-appender` 的 filename prefix。`Never` 使用精确文件名，其他策略的后缀由当前
/// `tracing-appender` 版本决定。本类型不暴露路径 getter，也不承诺历史文件清理。
///
/// # Examples
///
/// ```no_run
/// use axutils::logging::{LogFileConfig, LogRotation};
///
/// let _ = LogFileConfig::new("app.log").with_rotation(LogRotation::Never);
/// ```
#[derive(Clone)]
pub struct LogFileConfig {
    /// 逻辑日志文件路径；父目录与 UTF-8 文件名前缀在初始化时校验并创建。
    path: PathBuf,
    /// 日志文件轮转周期策略。
    rotation: LogRotation,
}

impl fmt::Debug for LogFileConfig {
    /// 仅输出轮转策略并对路径脱敏，避免在调试输出中暴露宿主目录路径。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogFileConfig")
            .field("path", &"<redacted>")
            .field("rotation", &self.rotation)
            .finish()
    }
}

impl LogFileConfig {
    /// 创建日志文件配置，默认按天切分。
    ///
    /// 路径只在 [`crate::utils::LogUtils::init`] 时校验和创建目录；构造本身不访问文件系统。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::logging::{LogFileConfig, LogRotation};
    ///
    /// let file = LogFileConfig::new(std::env::temp_dir().join("axutils.log"))
    ///     .with_rotation(LogRotation::Never);
    /// let _ = file;
    /// ```
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            rotation: LogRotation::Daily,
        }
    }

    /// 设置文件切分策略。
    ///
    /// 后一次调用会替换前一次策略；实际文件名后缀由 `tracing-appender` 决定。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::logging::{LogFileConfig, LogRotation};
    ///
    /// let _ = LogFileConfig::new("app.log").with_rotation(LogRotation::Hourly);
    /// ```
    #[must_use]
    pub fn with_rotation(mut self, rotation: LogRotation) -> Self {
        self.rotation = rotation;
        self
    }

    /// 校验配置路径、创建父目录并构造滚动文件 appender。
    pub(super) fn appender(&self) -> Result<RollingFileAppender, LogError> {
        // Path::file_name 契约保证不会返回空 OsStr，只需确认可转为 UTF-8 文件名前缀。
        let file_name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(LogError::InvalidPath)?;

        // file_name 存在时 parent() 必然返回 Some：单文件名相对路径返回 Some("")，映射到当前目录。
        let directory = match self.path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            Some(_) if self.path.is_relative() => Path::new("."),
            _ => return Err(LogError::InvalidPath),
        };

        std::fs::create_dir_all(directory)
            .map_err(|error| LogError::FileInit { kind: error.kind() })?;

        let rotation = match self.rotation {
            LogRotation::Never => Rotation::NEVER,
            LogRotation::Minutely => Rotation::MINUTELY,
            LogRotation::Hourly => Rotation::HOURLY,
            LogRotation::Daily => Rotation::DAILY,
        };

        RollingFileAppender::builder()
            .rotation(rotation)
            .filename_prefix(file_name)
            .build(directory)
            .map_err(|error| LogError::FileInit {
                kind: StdError::source(&error)
                    .and_then(|source| source.downcast_ref::<io::Error>())
                    .map_or(io::ErrorKind::Other, io::Error::kind),
            })
    }
}

/// `LogUtils` 的输出和过滤配置。
///
/// 默认只输出到标准输出，级别为 [`LogLevel::Info`]，并关闭 ANSI 转义码。通过
/// [`Self::with_file`] 可以改为文件输出或同时输出到标准输出和文件；一个配置至多安装一个
/// 文件 writer，后一次 `with_file` 会替换前一次配置。通过 [`Self::with_directives`] 可以
/// 为 `tracing` target 设置更具体的级别。
///
/// # Examples
///
/// ```no_run
/// use axutils::logging::{LogConfig, LogLevel};
///
/// let _ = LogConfig::new().with_level(LogLevel::Debug);
/// ```
#[derive(Clone)]
pub struct LogConfig {
    /// 是否向标准输出写入日志。
    pub(super) stdout: bool,
    /// 未被 directive 覆盖时的默认最低日志级别。
    pub(super) level: LogLevel,
    /// 可选的滚动日志文件输出配置。
    pub(super) file: Option<LogFileConfig>,
    /// 可选的逗号分隔 `tracing` target 过滤指令原文。
    pub(super) directives: Option<String>,
}

impl fmt::Debug for LogConfig {
    /// 输出脱敏后的日志开关与级别摘要，不回显过滤指令原文或文件路径。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogConfig")
            .field("stdout", &self.stdout)
            .field("level", &self.level)
            .field("file", &self.file)
            .field("has_directives", &self.directives.is_some())
            .finish()
    }
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            stdout: true,
            level: LogLevel::Info,
            file: None,
            directives: None,
        }
    }
}

impl LogConfig {
    /// 创建默认日志配置，等价于 [`Default::default`]。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::logging::LogConfig;
    ///
    /// let config = LogConfig::new();
    /// let _ = config;
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置是否输出到标准输出。
    ///
    /// 文件输出是否启用由 [`Self::with_file`] 单独决定；因此传入 `false` 并不会删除文件
    /// 配置。标准输出和文件都关闭时，初始化返回 [`LogError::InvalidConfig`]。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::logging::LogConfig;
    ///
    /// let _ = LogConfig::new().with_stdout(false);
    /// ```
    #[must_use]
    pub fn with_stdout(mut self, enabled: bool) -> Self {
        self.stdout = enabled;
        self
    }

    /// 设置两个输出目标共用的默认最低日志级别。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::logging::{LogConfig, LogLevel};
    ///
    /// let _ = LogConfig::new().with_level(LogLevel::Debug);
    /// ```
    #[must_use]
    pub fn with_level(mut self, level: LogLevel) -> Self {
        self.level = level;
        self
    }

    /// 设置按 `tracing` target 匹配的级别 directive。
    ///
    /// 多条 directive 使用逗号分隔；没有裸级别时，默认级别由 [`Self::with_level`] 提供，更
    /// 具体的 target directive 会覆盖默认级别。例如
    /// `lettre=off,rustls=off,tower_http=debug,sqlx::query=warn`。也可以显式传入裸级别 `off`
    /// 作为默认值，例如 `off,axutils=info,axutils::http=debug`，这样未匹配的 target 默认关闭。
    /// 支持的级别为 `trace`、`debug`、`info`、`warn`、`error` 和 `off`，忽略 ASCII 大小写。
    /// 裸 `warning` 或数字级别（如 `2`、`target=2`）会导致解析失败。若 target 名为
    /// `warning`，请显式写出级别，如 `warning=trace`。
    ///
    /// 字符串会在 [`crate::utils::LogUtils::init`] 时解析；解析失败返回
    /// `LogError::InvalidConfig { field: "filter" }`。后一次调用会替换前一次配置；空白字符串
    /// 表示不追加 target directive。逗号和外层级别等号两侧可留空白，选择器和级别内部的
    /// 空白会被拒绝。选择器可省略级别，此时使用 `trace`，例如 `app[work{count=2}]`；
    /// 一旦写出外层等号，级别就不能为空。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::logging::{LogConfig, LogLevel};
    ///
    /// let config = LogConfig::new()
    ///     .with_level(LogLevel::Info)
    ///     .with_directives("lettre=off,rustls=off,tower_http=debug,sqlx::query=warn");
    /// let _ = config;
    /// ```
    #[must_use]
    pub fn with_directives(mut self, directives: impl Into<String>) -> Self {
        let directives = directives.into();
        self.directives = if directives.trim().is_empty() {
            None
        } else {
            Some(directives)
        };
        self
    }

    /// 设置唯一的日志文件输出配置。
    ///
    /// 调用方传入的父目录会在初始化时创建；文件权限沿用操作系统默认创建权限/umask/ACL，
    /// 本 crate 不清理历史轮转文件。日志写入是同步 I/O，会占用产生日志的线程。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::logging::{LogConfig, LogFileConfig, LogRotation};
    ///
    /// let file = LogFileConfig::new("app.log").with_rotation(LogRotation::Never);
    /// let _ = LogConfig::new().with_stdout(false).with_file(file);
    /// ```
    #[must_use]
    pub fn with_file(mut self, file: LogFileConfig) -> Self {
        self.file = Some(file);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::{LogConfig, LogFileConfig, LogRotation};
    use crate::logging::facade::LogUtils;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn logging_configs_redact_debug_and_are_send_sync() {
        assert_send_sync::<LogConfig>();
        assert_send_sync::<LogFileConfig>();
        assert_send_sync::<LogUtils>();

        let secret_path = "/var/secret-tenant/private.log";
        let secret_directives = "secret_module=debug";
        let file = LogFileConfig::new(secret_path).with_rotation(LogRotation::Hourly);
        let config = LogConfig::new()
            .with_file(file)
            .with_directives(secret_directives);

        let rendered = format!("{config:?}");
        assert!(!rendered.contains(secret_path));
        assert!(!rendered.contains("secret-tenant"));
        assert!(!rendered.contains(secret_directives));
        assert!(rendered.contains("has_directives: true"));
    }
}
