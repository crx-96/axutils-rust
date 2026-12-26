//! `axutils-config`：多格式有界配置文件加载与深度受控反序列化子包。
//!
//! - 默认支持 JSON 与 `.env`（dotenv），通过可选 feature `yaml`/`toml`/`ini` 按需启用 YAML、
//!   TOML 与 INI 后端，通过 `async` feature 复用 `axutils-fs/async` 提供异步文件读取；
//! - 文件读取统一复用 `axutils-fs` 有界读取，并使用 `strip_prefix('\u{feff}')` 零搬移跳过 BOM；
//! - 无类型 [`ConfigValue`] 在 JSON / TOML 后端采用显式栈迭代构建并附带显式栈 `Drop`，避免深度递归爆栈；
//! - 有类型反序列化统一经由 `DepthBudgetDeserializer` 与栈上 `&Cell<Option<TypedErrorKind>>` 施加
//!   嵌套深度预算，并在 JSON 路径单遍同时完成深度、重复键与有类型反序列化；
//! - [`ConfigError`] 实现 [`axutils_core::error::ErrorMeta`]，全链路 `Display`/`Debug`/`source()` 脱敏。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

mod de;
mod depth;
mod env;
mod error;
mod format;
mod json;
mod loader;
mod telemetry;
mod value;

#[cfg(feature = "ini")]
mod ini;
#[cfg(feature = "toml")]
mod toml;
#[cfg(feature = "yaml")]
mod yaml;

use std::path::Path;

use serde::de::DeserializeOwned;

pub use error::ConfigError;
pub use format::ConfigFormat;
pub use loader::{
    ConfigLoader, DEFAULT_MAX_BYTES, DEFAULT_MAX_DEPTH, MAX_MAX_BYTES, MAX_MAX_DEPTH,
    MIN_MAX_BYTES, MIN_MAX_DEPTH,
};
pub use value::ConfigValue;

/// 使用默认 [`ConfigLoader`] 从磁盘读取配置文件并解析为无类型 [`ConfigValue`]。
pub fn load_value(path: impl AsRef<Path>) -> Result<ConfigValue, ConfigError> {
    ConfigLoader::new().load_value(path)
}

/// 使用默认 [`ConfigLoader`] 按显式格式从磁盘读取配置文件并解析为 [`ConfigValue`]。
pub fn load_value_as(
    path: impl AsRef<Path>,
    format: ConfigFormat,
) -> Result<ConfigValue, ConfigError> {
    ConfigLoader::new().with_format(format).load_value(path)
}

/// 使用默认 [`ConfigLoader`] 从磁盘读取配置文件并直接反序列化为目标类型 `T`。
pub fn load<T: DeserializeOwned>(path: impl AsRef<Path>) -> Result<T, ConfigError> {
    ConfigLoader::new().load(path)
}

/// 使用默认 [`ConfigLoader`] 按显式格式从磁盘读取配置文件并反序列化为目标类型 `T`。
pub fn load_as<T: DeserializeOwned>(
    path: impl AsRef<Path>,
    format: ConfigFormat,
) -> Result<T, ConfigError> {
    ConfigLoader::new().with_format(format).load(path)
}

/// 使用默认 [`ConfigLoader`] 解析内存中的配置文本为无类型 [`ConfigValue`]。
pub fn parse_value(text: &str, format: ConfigFormat) -> Result<ConfigValue, ConfigError> {
    ConfigLoader::new().parse_value(text, format)
}

/// 使用默认 [`ConfigLoader`] 将内存中的配置文本反序列化为目标类型 `T`。
pub fn parse<T: DeserializeOwned>(text: &str, format: ConfigFormat) -> Result<T, ConfigError> {
    ConfigLoader::new().parse(text, format)
}

/// 使用默认 [`ConfigLoader`] 在 Tokio 运行时中异步读取配置文件并解析为 [`ConfigValue`]。
#[cfg(feature = "async")]
pub async fn load_value_async(path: impl AsRef<Path>) -> Result<ConfigValue, ConfigError> {
    ConfigLoader::new().load_value_async(path).await
}

/// 使用默认 [`ConfigLoader`] 按显式格式异步读取配置文件并解析为 [`ConfigValue`]。
#[cfg(feature = "async")]
pub async fn load_value_as_async(
    path: impl AsRef<Path>,
    format: ConfigFormat,
) -> Result<ConfigValue, ConfigError> {
    ConfigLoader::new()
        .with_format(format)
        .load_value_async(path)
        .await
}

/// 使用默认 [`ConfigLoader`] 在 Tokio 运行时中异步读取配置文件并反序列化为目标类型 `T`。
#[cfg(feature = "async")]
pub async fn load_async<T: DeserializeOwned>(path: impl AsRef<Path>) -> Result<T, ConfigError> {
    ConfigLoader::new().load_async(path).await
}

/// 使用默认 [`ConfigLoader`] 按显式格式异步读取配置文件并反序列化为目标类型 `T`。
#[cfg(feature = "async")]
pub async fn load_as_async<T: DeserializeOwned>(
    path: impl AsRef<Path>,
    format: ConfigFormat,
) -> Result<T, ConfigError> {
    ConfigLoader::new()
        .with_format(format)
        .load_async(path)
        .await
}
