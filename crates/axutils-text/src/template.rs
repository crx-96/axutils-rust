//! 运行时模板渲染，支持 `strfmt` 与 `MiniJinja` 双引擎。
//!
//! 4.0 将旧版吞错返回 `Option<String>` 的接口升级为返回 `Result<String, TemplateError>` 的
//! [`render`]，并保留便捷回退入口 [`render_or_default`]。`strfmt` 后端使用自定义顶层
//! `FlatMapSerializer` 混合快路径：标量字段零 `serde_json::Value` 整树分配，嵌套集合/结构体
//! 局部序列化为紧凑 JSON。

#[cfg(feature = "template-strfmt")]
mod strfmt_fallback;
#[cfg(feature = "template-strfmt")]
mod strfmt_flat;
#[cfg(feature = "template-strfmt")]
mod strfmt_value;

use std::{error::Error, fmt};

#[cfg(feature = "template-minijinja")]
use std::sync::OnceLock;

use axutils_core::error::{ErrorCategory, ErrorMeta};
#[cfg(feature = "template-minijinja")]
use minijinja::{
    AutoEscape, Environment, ErrorKind as MiniJinjaErrorKind, UndefinedBehavior,
    value::Serde as MiniJinjaSerde,
};
use serde::Serialize;

/// 运行时模板渲染引擎选择。
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TemplateEngine {
    /// `strfmt` 引擎：使用 `{name}` 语法，仅支持扁平顶层变量。
    #[cfg(feature = "template-strfmt")]
    #[cfg_attr(docsrs, doc(cfg(feature = "template-strfmt")))]
    Strfmt,
    /// MiniJinja 引擎：使用 `{{ name }}` 语法，支持嵌套字段、数组、条件和循环。
    #[cfg(feature = "template-minijinja")]
    #[cfg_attr(docsrs, doc(cfg(feature = "template-minijinja")))]
    MiniJinja,
}

/// 模板渲染统一脱敏错误类型。
///
/// 不保留模板原文、上下文键值或底层引擎原始错误文本，[`Error::source`] 恒返回 `None`。
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TemplateError {
    /// 上下文无法序列化（或 `strfmt` 收到非映射/结构体顶层值、非有限浮点数）。
    ContextSerialization,
    /// 模板语法错误，无法解析。
    Syntax,
    /// 模板引用了上下文中未定义的变量。
    UndefinedVariable,
    /// 模板渲染期执行失败（如除零或格式说明符不兼容）。
    Render,
}

impl fmt::Display for TemplateError {
    /// 输出稳定脱敏错误说明，不泄露任何模板或上下文数据。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ContextSerialization => f.write_str("failed to serialize template context"),
            Self::Syntax => f.write_str("invalid template syntax"),
            Self::UndefinedVariable => f.write_str("undefined template variable"),
            Self::Render => f.write_str("template rendering failed"),
        }
    }
}

impl Error for TemplateError {}

impl ErrorMeta for TemplateError {
    /// 将上下文序列化、语法、变量缺失和渲染错误统一归类为 [`ErrorCategory::InvalidInput`]。
    fn category(&self) -> ErrorCategory {
        ErrorCategory::InvalidInput
    }

    /// 返回用于观测与告警的稳定蛇形错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::ContextSerialization => "template_context_serialization",
            Self::Syntax => "template_syntax",
            Self::UndefinedVariable => "template_undefined_variable",
            Self::Render => "template_render",
        }
    }
}

/// 使用显式指定的引擎渲染运行时模板，失败时返回脱敏 [`TemplateError`]。
///
/// MiniJinja 环境关闭自动 HTML 转义并开启严格未定义变量检查，变量值不会被二次当作模板解析。
///
/// # Errors
///
/// 上下文序列化失败返回 [`TemplateError::ContextSerialization`]；语法错误返回
/// [`TemplateError::Syntax`]；变量缺失返回 [`TemplateError::UndefinedVariable`]；其他执行错误
/// 返回 [`TemplateError::Render`]。
///
/// # Examples
///
/// ```
/// use axutils_text::template::{self, TemplateEngine};
/// use serde::Serialize;
///
/// #[derive(Serialize)]
/// struct Greeting<'a> {
///     name: &'a str,
/// }
///
/// let context = Greeting { name: "小王" };
/// #[cfg(feature = "template-strfmt")]
/// assert_eq!(
///     template::render("你好，{name}", &context, TemplateEngine::Strfmt).unwrap(),
///     "你好，小王",
/// );
/// #[cfg(feature = "template-minijinja")]
/// assert_eq!(
///     template::render("你好，{{ name }}", &context, TemplateEngine::MiniJinja).unwrap(),
///     "你好，小王",
/// );
/// ```
pub fn render<T: Serialize>(
    template: &str,
    context: &T,
    engine: TemplateEngine,
) -> Result<String, TemplateError> {
    match engine {
        #[cfg(feature = "template-strfmt")]
        TemplateEngine::Strfmt => strfmt_flat::render(template, context),
        #[cfg(feature = "template-minijinja")]
        TemplateEngine::MiniJinja => minijinja_render(template, context),
    }
}

/// 渲染模板并在失败时回退到 `default` 的拥有副本；成功渲染为空字符串时保留空串。
///
/// # Examples
///
/// ```
/// use axutils_text::template::{self, TemplateEngine};
/// use serde::Serialize;
///
/// #[derive(Serialize)]
/// struct Context<'a> {
///     name: &'a str,
/// }
///
/// let context = Context { name: "小王" };
/// #[cfg(feature = "template-strfmt")]
/// assert_eq!(
///     template::render_or_default("{missing}", &context, "匿名用户", TemplateEngine::Strfmt),
///     "匿名用户",
/// );
/// #[cfg(feature = "template-minijinja")]
/// assert_eq!(
///     template::render_or_default("{{ missing }}", &context, "匿名用户", TemplateEngine::MiniJinja),
///     "匿名用户",
/// );
/// ```
#[must_use]
pub fn render_or_default<T: Serialize>(
    template: &str,
    context: &T,
    default: &str,
    engine: TemplateEngine,
) -> String {
    render(template, context, engine).unwrap_or_else(|_| default.to_owned())
}

/// 进程级只读无业务状态 MiniJinja 渲染环境缓存。
#[cfg(feature = "template-minijinja")]
static MINIJINJA_ENVIRONMENT: OnceLock<Environment<'static>> = OnceLock::new();

/// 通过只读严格环境渲染一次性匿名 MiniJinja 模板。
#[cfg(feature = "template-minijinja")]
fn minijinja_render<T: Serialize>(template: &str, context: &T) -> Result<String, TemplateError> {
    let environment = MINIJINJA_ENVIRONMENT.get_or_init(|| {
        let mut environment = Environment::new();
        environment.set_undefined_behavior(UndefinedBehavior::Strict);
        environment.set_auto_escape_callback(|_| AutoEscape::None);
        environment
    });
    environment
        .render_str(template, MiniJinjaSerde(context))
        .map_err(|error| match error.kind() {
            MiniJinjaErrorKind::SyntaxError => TemplateError::Syntax,
            MiniJinjaErrorKind::UndefinedError => TemplateError::UndefinedVariable,
            _ => TemplateError::Render,
        })
}
