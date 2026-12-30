//! 配置加载器 [`ConfigLoader`]：复用 `axutils-fs` 有界读写、零搬移去 BOM 与格式分发。

use std::{io, path::Path};

use axutils_fs::FsError;
use serde::de::DeserializeOwned;

use crate::{
    de, env, error::ConfigError, format::ConfigFormat, json, telemetry, value::ConfigValue,
};

#[cfg(feature = "ini")]
use crate::ini;
#[cfg(feature = "toml")]
use crate::toml;
#[cfg(feature = "yaml")]
use crate::yaml;

/// 默认文件读取与 `.env` 展开字节预算（1 MiB）。
pub const DEFAULT_MAX_BYTES: usize = 1024 * 1024;
/// 允许配置的最小字节预算（1 KiB）。
pub const MIN_MAX_BYTES: usize = 1024;
/// 允许配置的最大字节预算（16 MiB）。
pub const MAX_MAX_BYTES: usize = 16 * 1024 * 1024;

/// 默认容器嵌套深度上限（根容器计为第 1 层）。
pub const DEFAULT_MAX_DEPTH: usize = 64;
/// 允许配置的最小嵌套深度上限。
pub const MIN_MAX_DEPTH: usize = 1;
/// 允许配置的最大嵌套深度上限。
pub const MAX_MAX_DEPTH: usize = 256;

/// 配置文件加载器：持有大小/深度上限、显式格式覆盖与 `.env` 环境回退策略。
///
/// 配置方法消费并返回新实例；读取与解析方法仅借用 `&self`，不持有文件句柄或可变缓存，
/// 可安全在多线程或并发异步任务中复用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigLoader {
    /// 显式覆盖文件读取格式；`None` 表示按文件名或扩展名自动推断。
    format_override: Option<ConfigFormat>,
    /// 文件读取与 `.env` 展开累计字节上限，范围 `[MIN_MAX_BYTES, MAX_MAX_BYTES]`。
    max_bytes: usize,
    /// 容器嵌套深度上限，范围 `[MIN_MAX_DEPTH, MAX_MAX_DEPTH]`。
    max_depth: usize,
    /// `.env` 插值缺失文件内键时是否允许回退读取进程环境变量。
    env_substitution: bool,
}

impl Default for ConfigLoader {
    /// 返回默认配置加载器（1 MiB 字节上限、64 层深度上限、允许 `.env` 环境回退）。
    fn default() -> Self {
        Self::new()
    }
}

impl ConfigLoader {
    /// 创建默认配置加载器。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            format_override: None,
            max_bytes: DEFAULT_MAX_BYTES,
            max_depth: DEFAULT_MAX_DEPTH,
            env_substitution: true,
        }
    }

    /// 显式指定文件读取格式，覆盖按路径扩展名推断的逻辑。
    #[must_use]
    pub const fn with_format(mut self, format: ConfigFormat) -> Self {
        self.format_override = Some(format);
        self
    }

    /// 设置文件读取与 `.env` 展开累计字节上限，允许范围 `[1 KiB, 16 MiB]`。
    pub fn with_max_bytes(mut self, max_bytes: usize) -> Result<Self, ConfigError> {
        if !(MIN_MAX_BYTES..=MAX_MAX_BYTES).contains(&max_bytes) {
            return Err(ConfigError::InvalidLimit);
        }
        self.max_bytes = max_bytes;
        Ok(self)
    }

    /// 设置嵌套深度上限，允许范围 `[1, 256]`；同时作用于无类型与有类型解析路径。
    pub fn with_max_depth(mut self, max_depth: usize) -> Result<Self, ConfigError> {
        if !(MIN_MAX_DEPTH..=MAX_MAX_DEPTH).contains(&max_depth) {
            return Err(ConfigError::InvalidLimit);
        }
        self.max_depth = max_depth;
        Ok(self)
    }

    /// 控制 `.env` 的 `${VAR}` 插值在文件内未找到键时是否回退读取进程环境变量。
    #[must_use]
    pub const fn with_env_substitution(mut self, enabled: bool) -> Self {
        self.env_substitution = enabled;
        self
    }

    /// 返回当前配置的字节上限。
    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// 返回当前配置的容器嵌套深度上限。
    #[must_use]
    pub const fn max_depth(&self) -> usize {
        self.max_depth
    }

    /// 返回 `.env` 环境回退开关当前值。
    #[must_use]
    pub const fn env_substitution(&self) -> bool {
        self.env_substitution
    }

    /// 从磁盘同步有界读取配置文件并解析为无类型 [`ConfigValue`]。
    pub fn load_value(&self, path: impl AsRef<Path>) -> Result<ConfigValue, ConfigError> {
        let path = path.as_ref();
        let format = self.resolve_format(path)?;
        let raw = self.read_bounded_sync(path)?;
        let text = strip_utf8_bom(&raw);
        self.parse_value(text, format)
    }

    /// 从磁盘同步有界读取配置文件并反序列化为目标类型 `T`。
    pub fn load<T: DeserializeOwned>(&self, path: impl AsRef<Path>) -> Result<T, ConfigError> {
        let path = path.as_ref();
        let format = self.resolve_format(path)?;
        let raw = self.read_bounded_sync(path)?;
        let text = strip_utf8_bom(&raw);
        self.parse(text, format)
    }

    /// 从磁盘同步加载可选配置文件为 [`ConfigValue`]；仅当文件不存在时返回 `Ok(None)`。
    ///
    /// 扩展名不支持、权限拒绝、超字节上限或解析错误仍正常返回 `Err`。
    pub fn load_value_optional(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<Option<ConfigValue>, ConfigError> {
        let path = path.as_ref();
        let format = self.resolve_format(path)?;
        let raw = match self.read_bounded_sync(path) {
            Ok(raw) => raw,
            Err(ConfigError::Io {
                kind: io::ErrorKind::NotFound,
                ..
            }) => return Ok(None),
            Err(error) => return Err(error),
        };
        let text = strip_utf8_bom(&raw);
        self.parse_value(text, format).map(Some)
    }

    /// 从磁盘同步加载可选配置文件并反序列化为目标类型 `T`；仅当文件不存在时返回 `Ok(None)`。
    pub fn load_optional<T: DeserializeOwned>(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<Option<T>, ConfigError> {
        let path = path.as_ref();
        let format = self.resolve_format(path)?;
        let raw = match self.read_bounded_sync(path) {
            Ok(raw) => raw,
            Err(ConfigError::Io {
                kind: io::ErrorKind::NotFound,
                ..
            }) => return Ok(None),
            Err(error) => return Err(error),
        };
        let text = strip_utf8_bom(&raw);
        self.parse(text, format).map(Some)
    }

    /// 将已解析或已合并的 [`ConfigValue`] 在 `max_depth` 保护下反序列化为强类型 `T`。
    pub fn deserialize_value<T: DeserializeOwned>(
        &self,
        value: &ConfigValue,
    ) -> Result<T, ConfigError> {
        de::deserialize(value, self.max_depth)
    }

    /// 按点号路径提取 [`ConfigValue`] 子节点并反序列化为强类型 `T`；路径不存在时返回 `Ok(None)`。
    pub fn deserialize_path<T: DeserializeOwned>(
        &self,
        value: &ConfigValue,
        path: &str,
    ) -> Result<Option<T>, ConfigError> {
        match value.get(path) {
            Some(sub) => self.deserialize_value(sub).map(Some),
            None => Ok(None),
        }
    }

    /// 在调用方 Tokio 运行时中异步有界读取配置文件并解析为无类型 [`ConfigValue`]。
    #[cfg(feature = "async")]
    #[cfg_attr(docsrs, doc(cfg(feature = "async")))]
    pub async fn load_value_async(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<ConfigValue, ConfigError> {
        let path = path.as_ref();
        let format = self.resolve_format(path)?;
        let raw = self.read_bounded_async(path).await?;
        let text = strip_utf8_bom(&raw);
        self.parse_value(text, format)
    }

    /// 在调用方 Tokio 运行时中异步有界读取配置文件并反序列化为目标类型 `T`。
    #[cfg(feature = "async")]
    #[cfg_attr(docsrs, doc(cfg(feature = "async")))]
    pub async fn load_async<T: DeserializeOwned>(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<T, ConfigError> {
        let path = path.as_ref();
        let format = self.resolve_format(path)?;
        let raw = self.read_bounded_async(path).await?;
        let text = strip_utf8_bom(&raw);
        self.parse(text, format)
    }

    /// 在 Tokio 运行时中异步加载可选配置文件为 [`ConfigValue`]；仅当文件不存在时返回 `Ok(None)`。
    #[cfg(feature = "async")]
    #[cfg_attr(docsrs, doc(cfg(feature = "async")))]
    pub async fn load_value_optional_async(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<Option<ConfigValue>, ConfigError> {
        let path = path.as_ref();
        let format = self.resolve_format(path)?;
        let raw = match self.read_bounded_async(path).await {
            Ok(raw) => raw,
            Err(ConfigError::Io {
                kind: io::ErrorKind::NotFound,
                ..
            }) => return Ok(None),
            Err(error) => return Err(error),
        };
        let text = strip_utf8_bom(&raw);
        self.parse_value(text, format).map(Some)
    }

    /// 在 Tokio 运行时中异步加载可选配置文件并反序列化为目标类型 `T`；仅当文件不存在时返回 `Ok(None)`。
    #[cfg(feature = "async")]
    #[cfg_attr(docsrs, doc(cfg(feature = "async")))]
    pub async fn load_optional_async<T: DeserializeOwned>(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<Option<T>, ConfigError> {
        let path = path.as_ref();
        let format = self.resolve_format(path)?;
        let raw = match self.read_bounded_async(path).await {
            Ok(raw) => raw,
            Err(ConfigError::Io {
                kind: io::ErrorKind::NotFound,
                ..
            }) => return Ok(None),
            Err(error) => return Err(error),
        };
        let text = strip_utf8_bom(&raw);
        self.parse(text, format).map(Some)
    }

    /// 将内存中的配置文本按指定格式解析为无类型 [`ConfigValue`]。
    pub fn parse_value(
        &self,
        text: &str,
        format: ConfigFormat,
    ) -> Result<ConfigValue, ConfigError> {
        let started = telemetry::start_timer();
        let result = match format {
            ConfigFormat::Json => json::parse_value(text, self.max_depth),
            ConfigFormat::Env => env::parse_value(text, self.env_substitution, self.max_bytes),
            #[cfg(feature = "yaml")]
            ConfigFormat::Yaml => yaml::parse_value(text, self.max_depth),
            #[cfg(feature = "toml")]
            ConfigFormat::Toml => toml::parse_value(text, self.max_depth),
            #[cfg(feature = "ini")]
            ConfigFormat::Ini => ini::parse_value(text, self.max_depth),
        };
        telemetry::record_parse(format, text.len(), &result, started);
        result
    }

    /// 将内存中的配置文本按指定格式反序列化为目标类型 `T`（全格式受 `max_depth` 保护）。
    pub fn parse<T: DeserializeOwned>(
        &self,
        text: &str,
        format: ConfigFormat,
    ) -> Result<T, ConfigError> {
        let started = telemetry::start_timer();
        let result = match format {
            ConfigFormat::Json => json::parse(text, self.max_depth),
            ConfigFormat::Env => env::parse_value(text, self.env_substitution, self.max_bytes)
                .and_then(|value| de::deserialize(&value, self.max_depth)),
            #[cfg(feature = "yaml")]
            ConfigFormat::Yaml => yaml::parse(text, self.max_depth),
            #[cfg(feature = "toml")]
            ConfigFormat::Toml => toml::parse(text, self.max_depth),
            #[cfg(feature = "ini")]
            ConfigFormat::Ini => ini::parse(text, self.max_depth),
        };
        telemetry::record_parse(format, text.len(), &result, started);
        result
    }

    /// 在文件读取前确定解析格式（优先使用显式格式覆盖）。
    fn resolve_format(&self, path: &Path) -> Result<ConfigFormat, ConfigError> {
        match self.format_override {
            Some(format) => Ok(format),
            None => ConfigFormat::from_path(path),
        }
    }

    /// 复用 `axutils-fs` 同步有界读取并记录脱敏观测事件。
    fn read_bounded_sync(&self, path: &Path) -> Result<String, ConfigError> {
        let started = telemetry::start_timer();
        let result = axutils_fs::read_to_string(path, self.max_bytes)
            .map_err(|error| map_fs_error(path, error));
        telemetry::record_read("sync", self.max_bytes, &result, started);
        result
    }

    /// 复用 `axutils-fs/async` 异步有界读取并记录脱敏观测事件。
    #[cfg(feature = "async")]
    async fn read_bounded_async(&self, path: &Path) -> Result<String, ConfigError> {
        let started = telemetry::start_timer();
        let result = axutils_fs::read_to_string_async(path, self.max_bytes)
            .await
            .map_err(|error| map_fs_error(path, error));
        telemetry::record_read("async", self.max_bytes, &result, started);
        result
    }
}

/// 零搬移跳过前导 UTF-8 BOM（`\u{feff}`），避免原 `Vec::drain(..3)` 导致的 `O(N)` 内存搬移。
#[inline]
fn strip_utf8_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// 将 `axutils-fs` 错误映射为语义等价的 [`ConfigError`]。
fn map_fs_error(path: &Path, error: FsError) -> ConfigError {
    match error {
        FsError::Io { path, kind, .. } => ConfigError::Io { path, kind },
        FsError::FileTooLarge { path, limit } => ConfigError::FileTooLarge { path, limit },
        FsError::NotUtf8 { path } => ConfigError::NotUtf8 { path },
        FsError::InvalidLimit { .. } | FsError::InvalidConfig { .. } => ConfigError::InvalidLimit,
        FsError::RuntimeRequired => ConfigError::RuntimeRequired,
        _ => ConfigError::Io {
            path: path.to_path_buf(),
            kind: io::ErrorKind::Other,
        },
    }
}
