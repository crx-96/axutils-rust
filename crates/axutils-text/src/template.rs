//! 运行时模板渲染，支持 `strfmt` 与 `MiniJinja` 双引擎。
//!
//! 4.0 将旧版吞错返回 `Option<String>` 的接口升级为返回 `Result<String, TemplateError>` 的
//! [`render`]，并保留便捷回退入口 [`render_or_default`]。`strfmt` 后端使用自定义顶层
//! `FlatMapSerializer` 混合快路径：标量字段零 `serde_json::Value` 整树分配，嵌套集合/结构体
//! 局部序列化为紧凑 JSON。

use std::{error::Error, fmt};

#[cfg(feature = "template-strfmt")]
use std::collections::HashMap;
#[cfg(feature = "template-minijinja")]
use std::sync::OnceLock;

#[cfg(feature = "template-strfmt")]
use axutils_codec::{float, int};
use axutils_core::error::{ErrorCategory, ErrorMeta};
#[cfg(feature = "template-minijinja")]
use minijinja::{
    AutoEscape, Environment, ErrorKind as MiniJinjaErrorKind, UndefinedBehavior,
    value::Serde as MiniJinjaSerde,
};
use serde::Serialize;
#[cfg(feature = "template-strfmt")]
use serde::ser::{
    self, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
    SerializeTupleStruct, SerializeTupleVariant, Serializer,
};
#[cfg(feature = "template-strfmt")]
use strfmt::FmtError;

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
        TemplateEngine::Strfmt => strfmt_render(template, context),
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

/// 使用混合快路径 `FlatMapSerializer` 收集扁平变量表并调用 `strfmt` 渲染。
#[cfg(feature = "template-strfmt")]
fn strfmt_render<T: Serialize>(template: &str, context: &T) -> Result<String, TemplateError> {
    let variables = context
        .serialize(FlatMapSerializer)
        .map_err(|_| TemplateError::ContextSerialization)?;
    strfmt::strfmt(template, &variables).map_err(|error| match error {
        FmtError::Invalid(_) => TemplateError::Syntax,
        FmtError::KeyError(_) => TemplateError::UndefinedVariable,
        FmtError::TypeError(_) => TemplateError::Render,
    })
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

/// `FlatMapSerializer` 内部轻量序列化错误标记，避免构建并泄露上游消息字符串。
#[cfg(feature = "template-strfmt")]
#[derive(Debug)]
struct FlatSerError;

#[cfg(feature = "template-strfmt")]
impl fmt::Display for FlatSerError {
    /// 仅输出静态错误描述。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("flat map serialization failed")
    }
}

#[cfg(feature = "template-strfmt")]
impl Error for FlatSerError {}

#[cfg(feature = "template-strfmt")]
impl ser::Error for FlatSerError {
    /// 丢弃上游动态错误文本，保持脱敏与零额外分配。
    fn custom<T: fmt::Display>(_msg: T) -> Self {
        Self
    }
}

/// 顶层 `Serialize -> HashMap<String, String>` 序列化器，仅接受映射或结构体。
#[cfg(feature = "template-strfmt")]
struct FlatMapSerializer;

#[cfg(feature = "template-strfmt")]
impl Serializer for FlatMapSerializer {
    type Ok = HashMap<String, String>;
    type Error = FlatSerError;

    type SerializeSeq = ser::Impossible<Self::Ok, Self::Error>;
    type SerializeTuple = ser::Impossible<Self::Ok, Self::Error>;
    type SerializeTupleStruct = ser::Impossible<Self::Ok, Self::Error>;
    type SerializeTupleVariant = ser::Impossible<Self::Ok, Self::Error>;
    type SerializeMap = FlatMapCollector;
    type SerializeStruct = FlatMapCollector;
    type SerializeStructVariant = ser::Impossible<Self::Ok, Self::Error>;

    fn serialize_bool(self, _: bool) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_i8(self, _: i8) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_i16(self, _: i16) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_i32(self, _: i32) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_i64(self, _: i64) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_i128(self, _: i128) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_u8(self, _: u8) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_u16(self, _: u16) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_u32(self, _: u32) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_u64(self, _: u64) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_u128(self, _: u128) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_f32(self, _: f32) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_f64(self, _: f64) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_char(self, _: char) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_str(self, _: &str) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_bytes(self, _: &[u8]) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        Ok(FlatMapCollector::with_capacity(len))
    }
    fn serialize_struct(
        self,
        _: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        Ok(FlatMapCollector::with_capacity(Some(len)))
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        Err(FlatSerError)
    }
}

/// 顶层映射与结构体字段收集器。
#[cfg(feature = "template-strfmt")]
struct FlatMapCollector {
    /// 已扁平化的变量键值表。
    entries: HashMap<String, String>,
    /// `serialize_key` 与 `serialize_value` 之间暂存的当前字段名。
    pending_key: Option<String>,
}

#[cfg(feature = "template-strfmt")]
impl FlatMapCollector {
    /// 根据提示长度预分配变量表。
    fn with_capacity(len: Option<usize>) -> Self {
        Self {
            entries: len.map_or_else(HashMap::new, HashMap::with_capacity),
            pending_key: None,
        }
    }
}

#[cfg(feature = "template-strfmt")]
impl SerializeMap for FlatMapCollector {
    type Ok = HashMap<String, String>;
    type Error = FlatSerError;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), Self::Error> {
        self.pending_key = Some(key.serialize(MapKeySerializer)?);
        Ok(())
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        let key = self.pending_key.take().ok_or(FlatSerError)?;
        let rendered = value.serialize(TopLevelValueSerializer)?;
        self.entries.insert(key, rendered);
        Ok(())
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        Ok(self.entries)
    }
}

#[cfg(feature = "template-strfmt")]
impl SerializeStruct for FlatMapCollector {
    type Ok = HashMap<String, String>;
    type Error = FlatSerError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        let rendered = value.serialize(TopLevelValueSerializer)?;
        self.entries.insert(key.to_owned(), rendered);
        Ok(())
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        Ok(self.entries)
    }
}

/// 顶层映射键序列化器，对齐 `serde_json` 对象键语义。
#[cfg(feature = "template-strfmt")]
struct MapKeySerializer;

#[cfg(feature = "template-strfmt")]
impl Serializer for MapKeySerializer {
    type Ok = String;
    type Error = FlatSerError;

    type SerializeSeq = ser::Impossible<Self::Ok, Self::Error>;
    type SerializeTuple = ser::Impossible<Self::Ok, Self::Error>;
    type SerializeTupleStruct = ser::Impossible<Self::Ok, Self::Error>;
    type SerializeTupleVariant = ser::Impossible<Self::Ok, Self::Error>;
    type SerializeMap = ser::Impossible<Self::Ok, Self::Error>;
    type SerializeStruct = ser::Impossible<Self::Ok, Self::Error>;
    type SerializeStructVariant = ser::Impossible<Self::Ok, Self::Error>;

    fn serialize_bool(self, _: bool) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_i8(self, v: i8) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_i16(self, v: i16) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_i32(self, v: i32) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_i64(self, v: i64) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_i128(self, v: i128) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u8(self, v: u8) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u16(self, v: u16) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u32(self, v: u32) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u64(self, v: u64) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u128(self, v: u128) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_f32(self, _: f32) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_f64(self, _: f64) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_char(self, v: char) -> Result<Self::Ok, Self::Error> {
        Ok(v.to_string())
    }
    fn serialize_str(self, v: &str) -> Result<Self::Ok, Self::Error> {
        Ok(v.to_owned())
    }
    fn serialize_bytes(self, _: &[u8]) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        Ok(variant.to_owned())
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<Self::Ok, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        Err(FlatSerError)
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        Err(FlatSerError)
    }
}

/// 顶层字段值序列化器：标量零 JSON 树直写，嵌套容器局部回退紧凑 JSON。
#[cfg(feature = "template-strfmt")]
struct TopLevelValueSerializer;

#[cfg(feature = "template-strfmt")]
impl Serializer for TopLevelValueSerializer {
    type Ok = String;
    type Error = FlatSerError;

    type SerializeSeq = JsonFallbackSeq;
    type SerializeTuple = JsonFallbackSeq;
    type SerializeTupleStruct = JsonFallbackSeq;
    type SerializeTupleVariant = JsonFallbackVariantSeq;
    type SerializeMap = JsonFallbackMap;
    type SerializeStruct = JsonFallbackStruct;
    type SerializeStructVariant = JsonFallbackStructVariant;

    fn serialize_bool(self, v: bool) -> Result<Self::Ok, Self::Error> {
        Ok(if v { "true" } else { "false" }.to_owned())
    }
    fn serialize_i8(self, v: i8) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_i16(self, v: i16) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_i32(self, v: i32) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_i64(self, v: i64) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_i128(self, v: i128) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u8(self, v: u8) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u16(self, v: u16) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u32(self, v: u32) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u64(self, v: u64) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u128(self, v: u128) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_f32(self, v: f32) -> Result<Self::Ok, Self::Error> {
        if !v.is_finite() {
            return Err(FlatSerError);
        }
        Ok(float::float_to_string(v))
    }
    fn serialize_f64(self, v: f64) -> Result<Self::Ok, Self::Error> {
        if !v.is_finite() {
            return Err(FlatSerError);
        }
        Ok(float::float_to_string(v))
    }
    fn serialize_char(self, v: char) -> Result<Self::Ok, Self::Error> {
        Ok(v.to_string())
    }
    fn serialize_str(self, v: &str) -> Result<Self::Ok, Self::Error> {
        Ok(v.to_owned())
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<Self::Ok, Self::Error> {
        serde_json::to_string(v).map_err(|_| FlatSerError)
    }
    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        Ok("null".to_owned())
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        Ok("null".to_owned())
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<Self::Ok, Self::Error> {
        Ok("null".to_owned())
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        Ok(variant.to_owned())
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        let mut out = Vec::new();
        let mut json = serde_json::Serializer::new(&mut out);
        let mut map = json.serialize_map(Some(1)).map_err(|_| FlatSerError)?;
        map.serialize_entry(variant, value)
            .map_err(|_| FlatSerError)?;
        SerializeMap::end(map).map_err(|_| FlatSerError)?;
        String::from_utf8(out).map_err(|_| FlatSerError)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        Ok(JsonFallbackSeq::new())
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Self::Error> {
        Ok(JsonFallbackSeq::new())
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        Ok(JsonFallbackSeq::new())
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        JsonFallbackVariantSeq::new(variant)
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        Ok(JsonFallbackMap::new())
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        Ok(JsonFallbackMap::new().into_struct())
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        JsonFallbackStructVariant::new(variant)
    }
}

/// 嵌套序列/元组的局部紧凑 JSON 缓冲编码器。
#[cfg(feature = "template-strfmt")]
struct JsonFallbackSeq {
    /// 累加输出字节缓冲区。
    buf: Vec<u8>,
    /// 是否尚未写入首个元素。
    first: bool,
}

#[cfg(feature = "template-strfmt")]
impl JsonFallbackSeq {
    /// 初始化带起始 `[` 的紧凑 JSON 序列缓冲区。
    fn new() -> Self {
        Self {
            buf: vec![b'['],
            first: true,
        }
    }

    /// 序列化并追加一个序列元素。
    fn push_elem<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), FlatSerError> {
        if !self.first {
            self.buf.push(b',');
        }
        self.first = false;
        serde_json::to_writer(&mut self.buf, value).map_err(|_| FlatSerError)
    }

    /// 追加收尾 `]` 并转换为 `String`。
    fn finish(mut self) -> Result<String, FlatSerError> {
        self.buf.push(b']');
        String::from_utf8(self.buf).map_err(|_| FlatSerError)
    }
}

#[cfg(feature = "template-strfmt")]
impl SerializeSeq for JsonFallbackSeq {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        self.push_elem(value)
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.finish()
    }
}

#[cfg(feature = "template-strfmt")]
impl SerializeTuple for JsonFallbackSeq {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        self.push_elem(value)
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.finish()
    }
}

#[cfg(feature = "template-strfmt")]
impl SerializeTupleStruct for JsonFallbackSeq {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        self.push_elem(value)
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.finish()
    }
}

/// 嵌套元组枚举变体的局部紧凑 JSON 编码器（格式为 `{"Variant":[...]}`）。
#[cfg(feature = "template-strfmt")]
struct JsonFallbackVariantSeq {
    /// 累加输出字节缓冲区。
    buf: Vec<u8>,
    /// 是否尚未写入首个元素。
    first: bool,
}

#[cfg(feature = "template-strfmt")]
impl JsonFallbackVariantSeq {
    /// 写入外层对象键与起始 `[`。
    fn new(variant: &str) -> Result<Self, FlatSerError> {
        let mut buf = vec![b'{'];
        serde_json::to_writer(&mut buf, variant).map_err(|_| FlatSerError)?;
        buf.extend_from_slice(b":[");
        Ok(Self { buf, first: true })
    }
}

#[cfg(feature = "template-strfmt")]
impl SerializeTupleVariant for JsonFallbackVariantSeq {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        if !self.first {
            self.buf.push(b',');
        }
        self.first = false;
        serde_json::to_writer(&mut self.buf, value).map_err(|_| FlatSerError)
    }
    fn end(mut self) -> Result<Self::Ok, Self::Error> {
        self.buf.extend_from_slice(b"]}");
        String::from_utf8(self.buf).map_err(|_| FlatSerError)
    }
}

/// 嵌套映射的局部紧凑 JSON 编码器。
#[cfg(feature = "template-strfmt")]
struct JsonFallbackMap {
    /// 累加输出字节缓冲区。
    buf: Vec<u8>,
    /// 是否尚未写入首个键值项。
    first: bool,
}

#[cfg(feature = "template-strfmt")]
impl JsonFallbackMap {
    /// 初始化带起始 `{` 的紧凑 JSON 对象缓冲区。
    fn new() -> Self {
        Self {
            buf: vec![b'{'],
            first: true,
        }
    }

    /// 转为结构体字段编码器。
    fn into_struct(self) -> JsonFallbackStruct {
        JsonFallbackStruct(self)
    }

    /// 先按 JSON 对象键规则将键归一化为字符串再转义写入，确保合法且与 `serde_json` 一致。
    fn write_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), FlatSerError> {
        let key_str = key.serialize(MapKeySerializer)?;
        if !self.first {
            self.buf.push(b',');
        }
        self.first = false;
        serde_json::to_writer(&mut self.buf, &key_str).map_err(|_| FlatSerError)?;
        self.buf.push(b':');
        Ok(())
    }

    /// 写入一个 JSON 对象值。
    fn write_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), FlatSerError> {
        serde_json::to_writer(&mut self.buf, value).map_err(|_| FlatSerError)
    }

    /// 追加收尾 `}` 并转换为 `String`。
    fn finish(mut self) -> Result<String, FlatSerError> {
        self.buf.push(b'}');
        String::from_utf8(self.buf).map_err(|_| FlatSerError)
    }
}

#[cfg(feature = "template-strfmt")]
impl SerializeMap for JsonFallbackMap {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), Self::Error> {
        self.write_key(key)
    }
    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        self.write_value(value)
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.finish()
    }
}

/// 嵌套结构体的局部紧凑 JSON 编码器。
#[cfg(feature = "template-strfmt")]
struct JsonFallbackStruct(JsonFallbackMap);

#[cfg(feature = "template-strfmt")]
impl SerializeStruct for JsonFallbackStruct {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.0.write_key(key)?;
        self.0.write_value(value)
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.0.finish()
    }
}

/// 嵌套结构体枚举变体的局部紧凑 JSON 编码器（格式为 `{"Variant":{...}}`）。
#[cfg(feature = "template-strfmt")]
struct JsonFallbackStructVariant {
    /// 内层对象缓冲区。
    inner: JsonFallbackMap,
}

#[cfg(feature = "template-strfmt")]
impl JsonFallbackStructVariant {
    /// 写入外层变体键与内层起始 `{`。
    fn new(variant: &str) -> Result<Self, FlatSerError> {
        let mut buf = vec![b'{'];
        serde_json::to_writer(&mut buf, variant).map_err(|_| FlatSerError)?;
        buf.extend_from_slice(b":{");
        Ok(Self {
            inner: JsonFallbackMap { buf, first: true },
        })
    }
}

#[cfg(feature = "template-strfmt")]
impl SerializeStructVariant for JsonFallbackStructVariant {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.inner.write_key(key)?;
        self.inner.write_value(value)
    }
    fn end(mut self) -> Result<Self::Ok, Self::Error> {
        self.inner.buf.extend_from_slice(b"}}");
        String::from_utf8(self.inner.buf).map_err(|_| FlatSerError)
    }
}
