//! 日志级别、输出目标、滚动策略与过滤配置。

use std::{
    error::Error as StdError,
    fmt, fs, io,
    path::{Path, PathBuf},
};

use tracing::Dispatch;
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
    /// 是否输出到标准输出。
    pub(crate) stdout: bool,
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
