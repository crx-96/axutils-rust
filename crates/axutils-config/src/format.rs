//! 配置文件格式识别。

use std::path::Path;

use crate::error::ConfigError;

/// 支持的配置文件格式枚举。
///
/// 未启用对应后端 feature 时，该变体不会出现在公共枚举中。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ConfigFormat {
    /// JSON；默认可用。
    Json,
    /// `.env`（dotenv）；默认可用，内置词法扫描与受控插值解析器。
    Env,
    /// YAML；需启用 `yaml` feature。
    #[cfg(feature = "yaml")]
    Yaml,
    /// TOML；需启用 `toml` feature。
    #[cfg(feature = "toml")]
    Toml,
    /// INI（`.ini`/`.cfg`/`.conf`）；需启用 `ini` feature。
    #[cfg(feature = "ini")]
    Ini,
}

impl ConfigFormat {
    /// 根据文件路径推断配置格式（文件名与扩展名均不区分 ASCII 大小写）。
    ///
    /// 文件名为 `.env` 或以 `.env.` 开头（如 `.env.local`）时优先识别为 [`Self::Env`]；
    /// 其余情况按扩展名映射：`json` -> JSON、`env` -> `.env`、`yaml`/`yml` -> YAML、
    /// `toml` -> TOML、`ini`/`cfg`/`conf` -> INI。
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();

        // 优先检查 `.env` / `.env.*` 文件名约定，不分配临时小写字符串。
        if let Some(name) = path.file_name().and_then(|name| name.to_str())
            && (name.eq_ignore_ascii_case(".env")
                || name
                    .as_bytes()
                    .get(..5)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b".env.")))
        {
            return Ok(Self::Env);
        }

        let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
            return Err(ConfigError::UnknownExtension);
        };

        if extension.eq_ignore_ascii_case("json") {
            return Ok(Self::Json);
        }
        if extension.eq_ignore_ascii_case("env") {
            return Ok(Self::Env);
        }
        if extension.eq_ignore_ascii_case("yaml") || extension.eq_ignore_ascii_case("yml") {
            #[cfg(feature = "yaml")]
            return Ok(Self::Yaml);
            #[cfg(not(feature = "yaml"))]
            return Err(ConfigError::FormatNotEnabled {
                extension: extension.to_ascii_lowercase(),
            });
        }
        if extension.eq_ignore_ascii_case("toml") {
            #[cfg(feature = "toml")]
            return Ok(Self::Toml);
            #[cfg(not(feature = "toml"))]
            return Err(ConfigError::FormatNotEnabled {
                extension: "toml".to_owned(),
            });
        }
        if extension.eq_ignore_ascii_case("ini")
            || extension.eq_ignore_ascii_case("cfg")
            || extension.eq_ignore_ascii_case("conf")
        {
            #[cfg(feature = "ini")]
            return Ok(Self::Ini);
            #[cfg(not(feature = "ini"))]
            return Err(ConfigError::FormatNotEnabled {
                extension: extension.to_ascii_lowercase(),
            });
        }

        Err(ConfigError::UnknownExtension)
    }

    /// 返回格式的稳定小写名称（如 `"json"`、`"env"`、`"yaml"`、`"toml"`、`"ini"`）。
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Env => "env",
            #[cfg(feature = "yaml")]
            Self::Yaml => "yaml",
            #[cfg(feature = "toml")]
            Self::Toml => "toml",
            #[cfg(feature = "ini")]
            Self::Ini => "ini",
        }
    }
}
