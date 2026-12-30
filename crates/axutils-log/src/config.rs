//! 日志级别、输出目标、滚动策略与过滤配置。

use std::{
    env,
    error::Error as StdError,
    fmt, fs, io,
    path::{Path, PathBuf},
};

use tracing::{Dispatch, dispatcher};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::fmt::MakeWriter;

use crate::{LogError, LogGuard, dispatch};

/// 日志级别过滤器。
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
    /// 将日志级别转换为 `EnvFilter` 使用的小写指令字符串。
    pub(crate) const fn as_directive(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// 控制台日志输出目标流。
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum LogStream {
    /// 输出到进程标准输出（默认）。
    #[default]
    Stdout,
    /// 输出到进程标准错误流，适合 CLI 工具避免污染管道数据。
    Stderr,
}

/// 日志文件的切分策略。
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

/// 滚动日志文件输出配置。
///
/// `path` 为逻辑文件路径：父目录会在构建 dispatch 或初始化全局日志时创建，文件名作为
/// `tracing-appender` 的 `filename_prefix`。[`LogRotation::Never`] 使用精确文件名，其余
/// 策略的时间戳后缀由 `tracing-appender` 决定。本类型对路径脱敏且不暴露路径 getter，也不
/// 承诺自动清理历史轮转文件。
#[derive(Clone)]
pub struct LogFileConfig {
    /// 逻辑日志文件路径；仅在初始化时校验并创建父目录。
    path: PathBuf,
    /// 日志文件切分周期策略。
    rotation: LogRotation,
}

impl fmt::Debug for LogFileConfig {
    /// 仅输出切分策略并对路径脱敏，避免调试日志泄露宿主目录结构。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LogFileConfig")
            .field("path", &"<redacted>")
            .field("rotation", &self.rotation)
            .finish()
    }
}

impl LogFileConfig {
    /// 创建日志文件配置，默认按天切分（[`LogRotation::Daily`]）。
    ///
    /// 构造本身不访问文件系统，路径合法性检查与父目录创建推迟到初始化阶段执行。
    #[must_use]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            rotation: LogRotation::Daily,
        }
    }

    /// 设置日志文件切分策略，后一次调用覆盖前一次设置。
    #[must_use]
    pub fn with_rotation(mut self, rotation: LogRotation) -> Self {
        self.rotation = rotation;
        self
    }

    /// 返回当前配置的切分策略。
    pub fn rotation(&self) -> LogRotation {
        self.rotation
    }

    /// 校验逻辑路径、创建父目录并构造 `tracing-appender` 滚动文件写入器。
    pub(crate) fn build_appender(&self) -> Result<RollingFileAppender, LogError> {
        // 先校验 basename 是否存在且为有效 UTF-8，避免把非 UTF-8 路径传入 appender。
        let file_name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(LogError::InvalidPath)?;

        // file_name 存在时 parent() 必然为 Some；相对单文件名返回空串时映射到当前目录。
        let directory = match self.path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            Some(_) if self.path.is_relative() => Path::new("."),
            _ => return Err(LogError::InvalidPath),
        };

        fs::create_dir_all(directory).map_err(|error| LogError::FileInit { kind: error.kind() })?;

        let rotation = match self.rotation {
            LogRotation::Never => Rotation::NEVER,
            LogRotation::Minutely => Rotation::MINUTELY,
            LogRotation::Hourly => Rotation::HOURLY,
            LogRotation::Daily => Rotation::DAILY,
        };

        // 仅提取底层 io::ErrorKind，避免第三方 appender 错误文本泄露文件路径。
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

/// 结构化日志的输出目标、级别与过滤配置。
///
/// 默认仅输出到标准输出，默认级别为 [`LogLevel::Info`]，关闭 ANSI 转义码。控制台与文件
/// 目标均通过 `tracing_appender::non_blocking` 在后台线程异步写入，并通过返回的
/// [`LogGuard`] 保证退出前刷盘。本配置不会读取 `RUST_LOG` 环境变量。
#[derive(Clone)]
pub struct LogConfig {
    /// 是否启用控制台输出（具体输出到 stdout 还是 stderr 由 `stream` 决定）。
    pub(crate) stdout: bool,
    /// 控制台日志输出目标流（默认 [`LogStream::Stdout`]）。
    pub(crate) stream: LogStream,
    /// 是否启用 ANSI 彩色转义码（默认 `false`）。
    pub(crate) ansi: bool,
    /// 是否在日志中附加线程 ID（默认 `false`）。
    pub(crate) thread_ids: bool,
    /// 是否在日志中附加源码文件名与行号（默认 `false`）。
    pub(crate) file_line: bool,
    /// 未被 directive 覆盖时的默认最低日志级别。
    pub(crate) level: LogLevel,
    /// 可选的滚动日志文件配置。
    pub(crate) file: Option<LogFileConfig>,
    /// 可选的逗号分隔 `tracing` target 过滤指令原文。
    pub(crate) directives: Option<String>,
}

impl fmt::Debug for LogConfig {
    /// 输出脱敏后的配置摘要，不回显过滤指令原文或文件路径。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LogConfig")
            .field("stdout", &self.stdout)
            .field("stream", &self.stream)
            .field("ansi", &self.ansi)
            .field("thread_ids", &self.thread_ids)
            .field("file_line", &self.file_line)
            .field("level", &self.level)
            .field("file", &self.file)
            .field("has_directives", &self.directives.is_some())
            .finish()
    }
}

impl Default for LogConfig {
    /// 默认启用标准输出、`Info` 级别且无文件与追加过滤规则。
    fn default() -> Self {
        Self {
            stdout: true,
            stream: LogStream::Stdout,
            ansi: false,
            thread_ids: false,
            file_line: false,
            level: LogLevel::Info,
            file: None,
            directives: None,
        }
    }
}

impl LogConfig {
    /// 创建默认日志配置，等价于 [`Default::default`]。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置是否输出到标准输出；不影响已设置的滚动文件配置。
    ///
    /// 若标准输出与文件输出同时关闭，初始化或构建 dispatch 时返回
    /// `LogError::InvalidConfig { field: "output" }`。
    #[must_use]
    pub fn with_stdout(mut self, enabled: bool) -> Self {
        self.stdout = enabled;
        self
    }

    /// 设置默认最低日志级别。
    #[must_use]
    pub fn with_level(mut self, level: LogLevel) -> Self {
        self.level = level;
        self
    }

    /// 设置按 `tracing` target 匹配的逗号分隔级别指令。
    ///
    /// 后一次调用会替换前一次设置；纯空白字符串表示清除追加指令。支持的级别名称为
    /// `trace`、`debug`、`info`、`warn`、`error` 和 `off`（忽略 ASCII 大小写），拒绝裸
    /// `warning`、数字级别别名（`0..=5`）、空级别以及选择器/级别内部空白。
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

    /// 设置唯一的滚动日志文件输出配置；后一次调用会覆盖前一次配置。
    #[must_use]
    pub fn with_file(mut self, file: LogFileConfig) -> Self {
        self.file = Some(file);
        self
    }

    /// 设置控制台日志输出目标流（`Stdout` 或 `Stderr`）；仅在启用控制台输出时生效。
    #[must_use]
    pub const fn with_stream(mut self, stream: LogStream) -> Self {
        self.stream = stream;
        self
    }

    /// 设置是否启用 ANSI 彩色转义码（默认 `false`）。
    #[must_use]
    pub const fn with_ansi(mut self, enabled: bool) -> Self {
        self.ansi = enabled;
        self
    }

    /// 设置是否在日志输出中附加当前线程 ID（默认 `false`）。
    #[must_use]
    pub const fn with_thread_ids(mut self, enabled: bool) -> Self {
        self.thread_ids = enabled;
        self
    }

    /// 设置是否在日志输出中附加源码文件名与行号（默认 `false`）。
    #[must_use]
    pub const fn with_file_line(mut self, enabled: bool) -> Self {
        self.file_line = enabled;
        self
    }

    /// 显式从指定环境变量名读取并叠加过滤指令（绝不隐式读取 `RUST_LOG`）。
    ///
    /// - 环境变量名空、含 `=` 或 NUL 时返回 `LogError::InvalidConfig { field: "filter" }`；
    /// - 环境变量未设置或为纯空白时保持当前配置不变；
    /// - 环境变量存在非空值时立即执行与 [`Self::with_directives`] 相同的严格白名单校验，
    ///   并叠加在已有指令之后（使环境变量规则拥有更高优先级）。
    pub fn with_env_directives(mut self, env_var: &str) -> Result<Self, LogError> {
        if env_var.is_empty() || env_var.contains('=') || env_var.contains('\0') {
            return Err(LogError::InvalidConfig { field: "filter" });
        }
        self.apply_env_directives_value(env::var(env_var))?;
        Ok(self)
    }

    /// 将已读取的环境变量结果校验并叠加到当前过滤指令（抽离以支持无全局环境变量副作用的单元测试）。
    fn apply_env_directives_value(
        &mut self,
        value: Result<String, env::VarError>,
    ) -> Result<(), LogError> {
        let raw = match value {
            Ok(val) => val,
            Err(env::VarError::NotPresent) => return Ok(()),
            Err(env::VarError::NotUnicode(_)) => {
                return Err(LogError::InvalidConfig { field: "filter" });
            }
        };
        if raw.trim().is_empty() {
            return Ok(());
        }
        let normalized = dispatch::normalize_directives(&raw)
            .map_err(|_| LogError::InvalidConfig { field: "filter" })?;
        let combined = match self.directives.take() {
            Some(existing) => format!("{existing},{normalized}"),
            None => normalized,
        };
        self.directives = Some(combined);
        let _ = dispatch::build_filter(self)?;
        Ok(())
    }

    /// 返回当前是否启用控制台输出。
    #[must_use]
    pub const fn stdout(&self) -> bool {
        self.stdout
    }

    /// 返回当前控制台输出流目标。
    #[must_use]
    pub const fn stream(&self) -> LogStream {
        self.stream
    }

    /// 返回是否启用 ANSI 彩色输出。
    #[must_use]
    pub const fn ansi(&self) -> bool {
        self.ansi
    }

    /// 返回是否输出线程 ID。
    #[must_use]
    pub const fn thread_ids(&self) -> bool {
        self.thread_ids
    }

    /// 返回是否输出源码文件与行号。
    #[must_use]
    pub const fn file_line(&self) -> bool {
        self.file_line
    }

    /// 返回当前默认最低日志级别。
    #[must_use]
    pub const fn level(&self) -> LogLevel {
        self.level
    }

    /// 返回当前配置的滚动日志文件引用（如已设置）。
    #[must_use]
    pub fn file(&self) -> Option<&LogFileConfig> {
        self.file.as_ref()
    }

    /// 在受控局部 [`Dispatch`] 作用域内执行同步闭包，并在退出作用域后可靠刷盘。
    ///
    /// 保证 [`LogGuard`] 晚于 [`dispatcher::with_default`] 析构，避免手动管理时因释放顺序
    /// 颠倒丢失尾部异步日志。
    pub fn run_scoped<F, R>(&self, f: F) -> Result<R, LogError>
    where
        F: FnOnce() -> R,
    {
        let (dispatch, _guard) = self.build_dispatch()?;
        Ok(dispatcher::with_default(&dispatch, f))
    }

    /// 基于当前配置构建局部作用域 [`Dispatch`] 与对应刷盘守卫 [`LogGuard`]。
    ///
    /// 该方法不会修改进程级全局 subscriber，适合与 [`tracing::dispatcher::with_default`]
    /// 配合实现单进程多线程并行测试完全隔离。
    pub fn build_dispatch(&self) -> Result<(Dispatch, LogGuard), LogError> {
        dispatch::build_dispatch(self)
    }

    /// 基于当前配置的过滤规则与自定义 `MakeWriter` 构建局部作用域 [`Dispatch`]。
    ///
    /// 调用方提供的 `writer` 直接接入 `tracing_subscriber::fmt`，不启动额外后台写入线程，
    /// 适合内存捕获与并行单元测试。
    pub fn build_dispatch_with_writer<W>(&self, writer: W) -> Result<Dispatch, LogError>
    where
        W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
    {
        dispatch::build_dispatch_with_writer(self, writer)
    }

    /// 基于当前配置安装进程级全局 `tracing` subscriber 并返回刷盘守卫 [`LogGuard`]。
    pub fn init_global(&self) -> Result<LogGuard, LogError> {
        dispatch::init_global_from_ref(self)
    }
}

#[cfg(test)]
mod tests {
    use std::{env::VarError, ffi::OsString};

    use super::LogConfig;
    use crate::LogError;

    #[test]
    fn apply_env_directives_handles_stacking_blank_invalid_and_non_unicode() {
        let mut cfg = LogConfig::new().with_directives("app=warn");
        cfg.apply_env_directives_value(Ok("app=debug,net=error".to_owned()))
            .unwrap();
        assert_eq!(
            cfg.directives.as_deref(),
            Some("app=warn,app=debug,net=error")
        );

        // 纯空白与缺失不改变已有指令。
        cfg.apply_env_directives_value(Ok("   \t ".to_owned()))
            .unwrap();
        cfg.apply_env_directives_value(Err(VarError::NotPresent))
            .unwrap();
        assert_eq!(
            cfg.directives.as_deref(),
            Some("app=warn,app=debug,net=error")
        );

        // 非法级别拼写与非 UTF-8 环境变量均被拒绝。
        let mut bad = LogConfig::new();
        assert_eq!(
            bad.apply_env_directives_value(Ok("warning".to_owned())),
            Err(LogError::InvalidConfig { field: "filter" })
        );
        assert_eq!(
            bad.apply_env_directives_value(Err(VarError::NotUnicode(OsString::from("bad")))),
            Err(LogError::InvalidConfig { field: "filter" })
        );
    }
}
