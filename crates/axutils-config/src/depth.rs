//! 有类型反序列化的深度预算包装器与 `&Cell` 结构化错误旁路通道。
//!
//! 彻底取代脆弱的 `\0axutils:config:` NUL 字符串哨兵：深度超限、重复键与整数越界直接
//! 写入栈上的 [`Cell<Option<TypedErrorKind>>`]，上游后端仅收到脱敏的占位错误消息。

mod access;
mod dup_key;
mod visitor;

use std::cell::Cell;

use serde::de::{Deserializer, Visitor};

use crate::error::ConfigError;
use visitor::DepthBudgetVisitor;

/// 通过栈上 [`Cell`] 旁路传递的结构化反序列化错误分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TypedErrorKind {
    /// 容器嵌套深度超出加载器配置上限。
    DepthLimitExceeded {
        /// 生效的深度上限。
        limit: usize,
    },
    /// 同一映射作用域内检测到重复键。
    DuplicateKey {
        /// 重复的键名。
        key: String,
    },
    /// 无类型整数超出 `i64` 表示范围。
    #[cfg(feature = "yaml")]
    ValueOutOfRange {
        /// 触发越界的键名（顶层标量时为空字符串）。
        key: String,
    },
}

impl TypedErrorKind {
    /// 将旁路错误分类直接转换为对外 [`ConfigError`]。
    pub(crate) fn into_config_error(self) -> ConfigError {
        match self {
            Self::DepthLimitExceeded { limit } => ConfigError::DepthLimitExceeded { limit },
            Self::DuplicateKey { key } => ConfigError::DuplicateKey { key },
            #[cfg(feature = "yaml")]
            Self::ValueOutOfRange { key } => ConfigError::ValueOutOfRange { key },
        }
    }
}

/// 若错误旁路槽尚空，则记录首个结构化错误（保留最先触发的根因）。
pub(crate) fn record_side_error(slot: &Cell<Option<TypedErrorKind>>, kind: TypedErrorKind) {
    let existing = slot.take();
    if existing.is_some() {
        slot.set(existing);
    } else {
        slot.set(Some(kind));
    }
}

/// 为任意 [`serde::Deserializer`] 施加容器嵌套深度预算（并可选执行单遍重复键拦截）的包装器。
pub(crate) struct DepthBudgetDeserializer<'a, D> {
    /// 底层格式反序列化器。
    inner: D,
    /// 当前节点剩余允许进入的容器层数；标量不消耗预算。
    remaining_depth: usize,
    /// 加载器配置的原始深度上限，用于构造精确错误诊断。
    limit: usize,
    /// 栈上结构化错误旁路槽。
    side_error: &'a Cell<Option<TypedErrorKind>>,
    /// 是否在每个映射作用域中同步检测重复键（JSON 单遍模式启用）。
    reject_duplicate_keys: bool,
}

impl<'a, D> DepthBudgetDeserializer<'a, D> {
    /// 创建带深度预算与可选重复键校验的反序列化器包装。
    pub(crate) fn new(
        inner: D,
        max_depth: usize,
        side_error: &'a Cell<Option<TypedErrorKind>>,
        reject_duplicate_keys: bool,
    ) -> Self {
        Self {
            inner,
            remaining_depth: max_depth,
            limit: max_depth,
            side_error,
            reject_duplicate_keys,
        }
    }

    /// 构造携带当前剩余预算的访客包装器。
    fn wrap_visitor<V>(&self, visitor: V) -> DepthBudgetVisitor<'a, V> {
        DepthBudgetVisitor {
            inner: visitor,
            remaining_depth: self.remaining_depth,
            limit: self.limit,
            side_error: self.side_error,
            reject_duplicate_keys: self.reject_duplicate_keys,
        }
    }
}

macro_rules! forward_scalar_method {
    ($method:ident) => {
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            self.inner.$method(visitor)
        }
    };
}

impl<'de, 'a, D> Deserializer<'de> for DepthBudgetDeserializer<'a, D>
where
    D: Deserializer<'de>,
{
    type Error = D::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_any(wrapped)
    }

    forward_scalar_method!(deserialize_bool);
    forward_scalar_method!(deserialize_i8);
    forward_scalar_method!(deserialize_i16);
    forward_scalar_method!(deserialize_i32);
    forward_scalar_method!(deserialize_i64);
    forward_scalar_method!(deserialize_i128);
    forward_scalar_method!(deserialize_u8);
    forward_scalar_method!(deserialize_u16);
    forward_scalar_method!(deserialize_u32);
    forward_scalar_method!(deserialize_u64);
    forward_scalar_method!(deserialize_u128);
    forward_scalar_method!(deserialize_f32);
    forward_scalar_method!(deserialize_f64);
    forward_scalar_method!(deserialize_char);
    forward_scalar_method!(deserialize_str);
    forward_scalar_method!(deserialize_string);
    forward_scalar_method!(deserialize_bytes);
    forward_scalar_method!(deserialize_byte_buf);
    forward_scalar_method!(deserialize_unit);
    forward_scalar_method!(deserialize_identifier);

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_option(wrapped)
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_unit_struct(name, visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_newtype_struct(name, wrapped)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_seq(wrapped)
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_tuple(len, wrapped)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_tuple_struct(name, len, wrapped)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_map(wrapped)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_struct(name, fields, wrapped)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_enum(name, variants, wrapped)
    }

    /// 被目标结构体忽略的未知字段也必须受深度与重复键预算监控，防止经由未知字段绕过保护。
    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let wrapped = self.wrap_visitor(visitor);
        self.inner.deserialize_any(wrapped)
    }

    fn is_human_readable(&self) -> bool {
        self.inner.is_human_readable()
    }
}
