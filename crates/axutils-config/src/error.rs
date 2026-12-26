//! 配置读取、格式识别与解析的脱敏错误模型。

use std::{error::Error as StdError, fmt, io, path::PathBuf};

use axutils_core::{
    error::{ErrorCategory, ErrorMeta},
    secret::REDACTED_PLACEHOLDER,
};

/// 配置文件读取、格式识别与解析过程中可能发生的脱敏错误。
///
/// - 结构体变体保留路径（供程序化检查）、键名、格式名、行列号与限额数值，绝不保存配置值
///   或原始出错行片段；
/// - [`fmt::Display`]、[`fmt::Debug`] 与 [`StdError::source`] 全链路脱敏，绝不回显文件路径、
///   配置值或未脱敏的底层解析器错误文本；
/// - 枚举标注 `#[non_exhaustive]`，后续次版本可扩展新分类而不破坏调用方匹配。
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigError {
    /// 打开或读取配置文件失败。
    Io {
        /// 调用方传入的文件路径（仅用于程序化匹配，不在格式化输出中泄露）。
        path: PathBuf,
        /// 底层 I/O 错误分类。
        kind: io::ErrorKind,
    },
    /// 文件大小超过 [`crate::ConfigLoader`] 配置的字节上限。
    FileTooLarge {
        /// 调用方传入的文件路径。
        path: PathBuf,
        /// 生效的字节上限。
        limit: usize,
    },
    /// `.env` 插值后的累计键与展开值超过配置的字节上限。
    ExpandedValueTooLarge {
        /// 生效的字节上限。
        limit: usize,
    },
    /// 文件内容不是严格合法的 UTF-8。
    NotUtf8 {
        /// 调用方传入的文件路径。
        path: PathBuf,
    },
    /// 无法从文件名或扩展名推断配置格式。
    UnknownExtension,
    /// 扩展名对应的格式已知，但对应后端 feature 未启用。
    FormatNotEnabled {
        /// 识别出的小写扩展名。
        extension: String,
    },
    /// 语法或有类型反序列化失败；不包含出错行原文或配置值。
    Parse {
        /// 稳定格式标识，如 `"json"`、`"yaml"`、`"toml"`、`"ini"`、`"env"`。
        format: &'static str,
        /// 出错的一基行号（可用时）。
        line: Option<usize>,
        /// 出错的一基列号（可用时）。
        column: Option<usize>,
    },
    /// 容器嵌套深度超过 [`crate::ConfigLoader`] 配置的上限。
    DepthLimitExceeded {
        /// 生效的嵌套深度上限。
        limit: usize,
    },
    /// 同一作用域内出现重复键。
    DuplicateKey {
        /// 重复键名。
        key: String,
    },
    /// `.env` 插值引用了文件中与允许回退的进程环境中均未定义的变量。
    UndefinedVariable {
        /// 未定义的变量名。
        key: String,
        /// 引用发生的一基行号。
        line: usize,
    },
    /// 整数超出 `i64` 可表示范围。
    ValueOutOfRange {
        /// 触发越界的键名；顶层标量时可能为空字符串。
        key: String,
    },
    /// INI / `.env` 有类型反序列化时，值与目标字段期望类型不匹配。
    TypeMismatch {
        /// 触发错误的键名。
        key: String,
        /// 期望的稳定类型说明。
        expected: &'static str,
    },
    /// 调用方传入的资源上限参数超出允许范围。
    InvalidLimit,
    /// 异步配置读取入口首次轮询时不存在活跃的 Tokio 运行时。
    RuntimeRequired,
}

impl fmt::Display for ConfigError {
    /// 输出脱敏的配置错误说明，绝不暴露文件路径、配置值或底层原文片段。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { kind, .. } => write!(formatter, "failed to read config file: {kind}"),
            Self::FileTooLarge { limit, .. } => {
                write!(formatter, "config file exceeds the {limit}-byte size limit")
            }
            Self::ExpandedValueTooLarge { limit } => write!(
                formatter,
                "expanded env config exceeds the {limit}-byte size limit"
            ),
            Self::NotUtf8 { .. } => formatter.write_str("config file is not valid UTF-8"),
            Self::UnknownExtension => {
                formatter.write_str("could not infer a config format from the file extension")
            }
            Self::FormatNotEnabled { extension } => write!(
                formatter,
                "config format for extension `{extension}` requires enabling its backend feature"
            ),
            Self::Parse {
                format,
                line,
                column,
            } => match (line, column) {
                (Some(line), Some(column)) => write!(
                    formatter,
                    "failed to parse {format} config at line {line}, column {column}"
                ),
                (Some(line), None) => {
                    write!(formatter, "failed to parse {format} config at line {line}")
                }
                _ => write!(formatter, "failed to parse {format} config"),
            },
            Self::DepthLimitExceeded { limit } => write!(
                formatter,
                "config nesting depth exceeds the configured limit of {limit}"
            ),
            Self::DuplicateKey { key } => write!(formatter, "duplicate config key `{key}`"),
            Self::UndefinedVariable { key, line } => write!(
                formatter,
                "undefined variable `{key}` referenced at line {line}"
            ),
            Self::ValueOutOfRange { key } => {
                write!(formatter, "value for key `{key}` is out of range")
            }
            Self::TypeMismatch { key, expected } => {
                write!(formatter, "value for key `{key}` is not a valid {expected}")
            }
            Self::InvalidLimit => formatter.write_str("the provided resource limit is invalid"),
            Self::RuntimeRequired => formatter.write_str("a Tokio runtime is required"),
        }
    }
}

impl fmt::Debug for ConfigError {
    /// 调试输出将所有路径字段替换为脱敏占位符，避免结构化日志泄露敏感文件路径。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { kind, .. } => formatter
                .debug_struct("Io")
                .field("path", &REDACTED_PLACEHOLDER)
                .field("kind", kind)
                .finish(),
            Self::FileTooLarge { limit, .. } => formatter
                .debug_struct("FileTooLarge")
                .field("path", &REDACTED_PLACEHOLDER)
                .field("limit", limit)
                .finish(),
            Self::ExpandedValueTooLarge { limit } => formatter
                .debug_struct("ExpandedValueTooLarge")
                .field("limit", limit)
                .finish(),
            Self::NotUtf8 { .. } => formatter
                .debug_struct("NotUtf8")
                .field("path", &REDACTED_PLACEHOLDER)
                .finish(),
            Self::UnknownExtension => formatter.write_str("UnknownExtension"),
            Self::FormatNotEnabled { extension } => formatter
                .debug_struct("FormatNotEnabled")
                .field("extension", extension)
                .finish(),
            Self::Parse {
                format,
                line,
                column,
            } => formatter
                .debug_struct("Parse")
                .field("format", format)
                .field("line", line)
                .field("column", column)
                .finish(),
            Self::DepthLimitExceeded { limit } => formatter
                .debug_struct("DepthLimitExceeded")
                .field("limit", limit)
                .finish(),
            Self::DuplicateKey { key } => formatter
                .debug_struct("DuplicateKey")
                .field("key", key)
                .finish(),
            Self::UndefinedVariable { key, line } => formatter
                .debug_struct("UndefinedVariable")
                .field("key", key)
                .field("line", line)
                .finish(),
            Self::ValueOutOfRange { key } => formatter
                .debug_struct("ValueOutOfRange")
                .field("key", key)
                .finish(),
            Self::TypeMismatch { key, expected } => formatter
                .debug_struct("TypeMismatch")
                .field("key", key)
                .field("expected", expected)
                .finish(),
            Self::InvalidLimit => formatter.write_str("InvalidLimit"),
            Self::RuntimeRequired => formatter.write_str("RuntimeRequired"),
        }
    }
}

impl StdError for ConfigError {}

impl ErrorMeta for ConfigError {
    /// 将配置错误映射为统一高层 [`ErrorCategory`]。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::Io { kind, .. } => match kind {
                io::ErrorKind::PermissionDenied => ErrorCategory::Auth,
                io::ErrorKind::TimedOut => ErrorCategory::Timeout,
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock => {
                    ErrorCategory::Unavailable
                }
                _ => ErrorCategory::Io,
            },
            Self::FileTooLarge { .. }
            | Self::ExpandedValueTooLarge { .. }
            | Self::DepthLimitExceeded { .. }
            | Self::ValueOutOfRange { .. }
            | Self::TypeMismatch { .. }
            | Self::InvalidLimit => ErrorCategory::InvalidInput,
            Self::NotUtf8 { .. } | Self::Parse { .. } => ErrorCategory::Codec,
            Self::DuplicateKey { .. } => ErrorCategory::Conflict,
            Self::UnknownExtension
            | Self::FormatNotEnabled { .. }
            | Self::UndefinedVariable { .. }
            | Self::RuntimeRequired => ErrorCategory::Config,
        }
    }

    /// 返回稳定脱敏错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::Io { .. } => "config_io",
            Self::FileTooLarge { .. } => "config_file_too_large",
            Self::ExpandedValueTooLarge { .. } => "config_expanded_value_too_large",
            Self::NotUtf8 { .. } => "config_not_utf8",
            Self::UnknownExtension => "config_unknown_extension",
            Self::FormatNotEnabled { .. } => "config_format_not_enabled",
            Self::Parse { .. } => "config_parse",
            Self::DepthLimitExceeded { .. } => "config_depth_limit_exceeded",
            Self::DuplicateKey { .. } => "config_duplicate_key",
            Self::UndefinedVariable { .. } => "config_undefined_variable",
            Self::ValueOutOfRange { .. } => "config_value_out_of_range",
            Self::TypeMismatch { .. } => "config_type_mismatch",
            Self::InvalidLimit => "config_invalid_limit",
            Self::RuntimeRequired => "config_runtime_required",
        }
    }

    /// 仅瞬态 I/O 错误具备可重试语义。
    fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Io {
                kind: io::ErrorKind::Interrupted
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::WouldBlock,
                ..
            }
        )
    }
}

/// 计算字节偏移量在 UTF-8 文本中对应的一基行号与列号（按 Unicode 标量值计数）。
#[cfg(feature = "toml")]
pub(crate) fn line_column_at(text: &str, byte_offset: usize) -> (usize, usize) {
    let mut offset = byte_offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let mut line = 1usize;
    let mut line_start = 0usize;

    for (index, byte) in text.as_bytes()[..offset].iter().enumerate() {
        if *byte == b'\n' {
            line += 1;
            line_start = index + 1;
        }
    }

    let column = text[line_start..offset].chars().count() + 1;
    (line, column)
}
