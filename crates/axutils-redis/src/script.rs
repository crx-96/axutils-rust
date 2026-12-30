//! Redis Lua 脚本（`EVAL` / `EVAL_RO`）有界响应类型与统一命令规格。
//!
//! 本模块提供脱敏且递归深度与字节/项数受控的 [`RedisScriptReply`]，并在启用 `sync` 或
//! `async` feature 时复用 [`crate::commands::CommandSpec`] 完成脚本非空校验、key/arg 预算、
//! Cluster 同槽检查与 RESP3 `Attribute` 剥离解码。

#[cfg(any(feature = "sync", feature = "async"))]
use std::marker::PhantomData;

#[cfg(any(feature = "sync", feature = "async"))]
use redis::{Value, cmd as redis_cmd};

#[cfg(any(feature = "sync", feature = "async"))]
use crate::{
    codec,
    commands::{
        CommandSpec, PreparedCommand, add_batch_bytes, add_response_bytes, check_key_slots,
        validate_key,
    },
    config::RedisLimits,
    error::{RedisError, RedisTransportErrorKind},
};

/// Lua 脚本响应嵌套数组的最大允许递归深度。
#[cfg(any(feature = "sync", feature = "async"))]
pub(crate) const MAX_SCRIPT_REPLY_DEPTH: usize = 16;

/// 单节点最多剥离的 RESP3 外层 `Attribute` 包装层数，防止恶意嵌套触发栈溢出。
#[cfg(any(feature = "sync", feature = "async"))]
const MAX_ATTRIBUTE_WRAPPERS: usize = 16;

/// Redis Lua 脚本（`EVAL` / `EVAL_RO`）的结构化有界返回值。
///
/// 解码过程强制施加嵌套深度（最大 16 层）、集合总项数（`max_collection_items`）、
/// 单值字节（`max_value_bytes`）与累计响应字节（`max_response_bytes`）预算，并自动剥离
/// RESP3 `Attribute` 元数据包装。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RedisScriptReply {
    /// Redis 空值（`nil` / Lua `false`）。
    Nil,
    /// Redis 64 位有符号整数（Lua number / `true`）。
    Int(i64),
    /// Redis BulkString、SimpleString、Okay 或 VerbatimString 原始字节。
    Bytes(Vec<u8>),
    /// Redis 数组响应（递归深度受限于 16 层）。
    Array(Vec<RedisScriptReply>),
}

/// `EVAL` / `EVAL_RO` 命令规格：同步与异步客户端共享同一份本地预算、同槽检查与有界解码逻辑。
#[cfg(any(feature = "sync", feature = "async"))]
pub(crate) struct EvalSpec<'a, IK, K, IA, A> {
    /// `true` 发送只读 `EVAL_RO`，`false` 发送可写 `EVAL`。
    readonly: bool,
    /// Lua 脚本源码。
    script: &'a str,
    /// 键迭代器（映射到 `KEYS[1..=N]`）。
    keys: IK,
    /// 参数迭代器（映射到 `ARGV[1..=M]`）。
    args: IA,
    /// 键与参数元素类型标记。
    _marker: PhantomData<fn() -> (K, A)>,
}

#[cfg(any(feature = "sync", feature = "async"))]
impl<'a, IK, K, IA, A> EvalSpec<'a, IK, K, IA, A> {
    /// 构造 `EVAL` 或 `EVAL_RO` 命令规格。
    pub(crate) const fn new(readonly: bool, script: &'a str, keys: IK, args: IA) -> Self {
        Self {
            readonly,
            script,
            keys,
            args,
            _marker: PhantomData,
        }
    }
}

#[cfg(any(feature = "sync", feature = "async"))]
impl<IK, K, IA, A> CommandSpec for EvalSpec<'_, IK, K, IA, A>
where
    IK: IntoIterator<Item = K>,
    K: AsRef<[u8]>,
    IA: IntoIterator<Item = A>,
    A: AsRef<[u8]>,
{
    type Wire = Value;
    type Output = RedisScriptReply;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        if self.script.is_empty() {
            return Err(RedisError::InvalidScript);
        }
        if self.script.len() > limits.max_value_bytes {
            return Err(RedisError::ValueTooLarge {
                limit: limits.max_value_bytes,
            });
        }

        let mut total_items = 0usize;
        let mut total_bytes = 0usize;
        let mut validated_keys: Vec<K> = Vec::new();

        for key in self.keys {
            if total_items >= limits.max_batch_items {
                return Err(RedisError::ValueTooLarge {
                    limit: limits.max_batch_items,
                });
            }
            let slice = validate_key(&key, limits)?;
            total_bytes = add_batch_bytes(total_bytes, slice.len(), limits)?;
            total_items += 1;
            validated_keys.push(key);
        }

        check_key_slots(validated_keys.iter().map(AsRef::as_ref), limits)?;

        let mut cmd = redis_cmd(if self.readonly { "EVAL_RO" } else { "EVAL" });
        cmd.arg(self.script).arg(validated_keys.len());
        for key in &validated_keys {
            cmd.arg(key.as_ref());
        }

        for arg in self.args {
            if total_items >= limits.max_batch_items {
                return Err(RedisError::ValueTooLarge {
                    limit: limits.max_batch_items,
                });
            }
            let raw = codec::raw(&arg, limits.max_value_bytes)?;
            total_bytes = add_batch_bytes(total_bytes, raw.len(), limits)?;
            total_items += 1;
            cmd.arg(raw);
        }

        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        decode_script_reply(wire, limits)
    }
}

/// 将底层 `redis::Value` 递归解码为受深度、项数与累计字节预算约束的 [`RedisScriptReply`]。
#[cfg(any(feature = "sync", feature = "async"))]
pub(crate) fn decode_script_reply(
    value: Value,
    limits: &RedisLimits,
) -> Result<RedisScriptReply, RedisError> {
    let mut items_seen = 0usize;
    let mut bytes_seen = 0usize;
    decode_script_value(value, limits, 0, &mut items_seen, &mut bytes_seen)
}

/// 剥离有限层数的 RESP3 `Attribute` 包装，超过上限按协议错误拒绝。
#[cfg(any(feature = "sync", feature = "async"))]
fn strip_attributes_bounded(mut value: Value) -> Result<Value, RedisError> {
    let mut depth = 0usize;
    while let Value::Attribute { data, .. } = value {
        if depth >= MAX_ATTRIBUTE_WRAPPERS {
            return Err(RedisError::Transport(RedisTransportErrorKind::Protocol));
        }
        depth += 1;
        value = *data;
    }
    Ok(value)
}

/// 递归解码单个 RESP 节点，强制执行深度、总项数、单值字节与总响应字节上限。
#[cfg(any(feature = "sync", feature = "async"))]
fn decode_script_value(
    value: Value,
    limits: &RedisLimits,
    depth: usize,
    items_seen: &mut usize,
    bytes_seen: &mut usize,
) -> Result<RedisScriptReply, RedisError> {
    let value = strip_attributes_bounded(value)?;
    match value {
        Value::Nil => Ok(RedisScriptReply::Nil),
        Value::Int(number) => Ok(RedisScriptReply::Int(number)),
        Value::BulkString(bytes) => {
            *bytes_seen = add_response_bytes(*bytes_seen, &bytes, limits)?;
            Ok(RedisScriptReply::Bytes(bytes))
        }
        Value::SimpleString(text) => {
            let bytes = text.into_bytes();
            *bytes_seen = add_response_bytes(*bytes_seen, &bytes, limits)?;
            Ok(RedisScriptReply::Bytes(bytes))
        }
        Value::Okay => {
            let bytes = b"OK".to_vec();
            *bytes_seen = add_response_bytes(*bytes_seen, &bytes, limits)?;
            Ok(RedisScriptReply::Bytes(bytes))
        }
        Value::VerbatimString { text, .. } => {
            let bytes = text.into_bytes();
            *bytes_seen = add_response_bytes(*bytes_seen, &bytes, limits)?;
            Ok(RedisScriptReply::Bytes(bytes))
        }
        Value::Array(items) => {
            if depth >= MAX_SCRIPT_REPLY_DEPTH {
                return Err(RedisError::Transport(RedisTransportErrorKind::Protocol));
            }
            let next_items =
                items_seen
                    .checked_add(items.len())
                    .ok_or(RedisError::CollectionTooLarge {
                        limit: limits.max_collection_items,
                    })?;
            if next_items > limits.max_collection_items {
                return Err(RedisError::CollectionTooLarge {
                    limit: limits.max_collection_items,
                });
            }
            *items_seen = next_items;

            let mut decoded = Vec::with_capacity(items.len());
            for item in items {
                decoded.push(decode_script_value(
                    item,
                    limits,
                    depth + 1,
                    items_seen,
                    bytes_seen,
                )?);
            }
            Ok(RedisScriptReply::Array(decoded))
        }
        Value::ServerError(_) => Err(RedisError::Transport(RedisTransportErrorKind::Server)),
        _ => Err(RedisError::Transport(RedisTransportErrorKind::Protocol)),
    }
}

#[cfg(all(test, any(feature = "sync", feature = "async")))]
mod tests {
    use redis::Value;

    use super::{MAX_SCRIPT_REPLY_DEPTH, RedisScriptReply, decode_script_reply};
    use crate::{
        config::RedisConfig,
        error::{RedisError, RedisTransportErrorKind},
    };

    #[test]
    fn decodes_scalars_arrays_and_strips_resp3_attributes() {
        let limits = RedisConfig::single("redis://127.0.0.1:6379/0")
            .unwrap()
            .limits;

        let wrapped = Value::Attribute {
            data: Box::new(Value::Array(vec![
                Value::Nil,
                Value::Int(42),
                Value::Okay,
                Value::SimpleString("pong".to_owned()),
                Value::Attribute {
                    data: Box::new(Value::BulkString(b"bin".to_vec())),
                    attributes: vec![],
                },
            ])),
            attributes: vec![(Value::SimpleString("ttl".to_owned()), Value::Int(10))],
        };

        assert_eq!(
            decode_script_reply(wrapped, &limits).unwrap(),
            RedisScriptReply::Array(vec![
                RedisScriptReply::Nil,
                RedisScriptReply::Int(42),
                RedisScriptReply::Bytes(b"OK".to_vec()),
                RedisScriptReply::Bytes(b"pong".to_vec()),
                RedisScriptReply::Bytes(b"bin".to_vec()),
            ])
        );
    }

    #[test]
    fn rejects_excessive_depth_collection_and_response_budgets() {
        let limits = RedisConfig::single("redis://127.0.0.1:6379/0")
            .unwrap()
            .with_max_collection_items(3)
            .unwrap()
            .with_max_value_bytes(4)
            .unwrap()
            .with_max_response_bytes(5)
            .unwrap()
            .limits;

        // 恰好 MAX_SCRIPT_REPLY_DEPTH 层嵌套合法；多 1 层即触发协议拒绝。
        let mut ok_nested = Value::Int(1);
        for _ in 0..MAX_SCRIPT_REPLY_DEPTH {
            ok_nested = Value::Array(vec![ok_nested]);
        }
        let deep_limits = RedisConfig::single("redis://127.0.0.1:6379/0")
            .unwrap()
            .limits;
        assert!(decode_script_reply(ok_nested.clone(), &deep_limits).is_ok());

        let too_deep = Value::Array(vec![ok_nested]);
        assert_eq!(
            decode_script_reply(too_deep, &deep_limits),
            Err(RedisError::Transport(RedisTransportErrorKind::Protocol))
        );

        // 总集合项数超限（跨嵌套累计）
        let too_many_items = Value::Array(vec![
            Value::Int(1),
            Value::Array(vec![Value::Int(2), Value::Int(3)]),
        ]);
        assert_eq!(
            decode_script_reply(too_many_items, &limits),
            Err(RedisError::CollectionTooLarge { limit: 3 })
        );

        // 单值超限
        assert_eq!(
            decode_script_reply(Value::BulkString(b"12345".to_vec()), &limits),
            Err(RedisError::ValueTooLarge { limit: 4 })
        );

        // 累计响应字节超限
        let too_many_bytes = Value::Array(vec![
            Value::BulkString(b"123".to_vec()),
            Value::BulkString(b"456".to_vec()),
        ]);
        assert_eq!(
            decode_script_reply(too_many_bytes, &limits),
            Err(RedisError::ResponseTooLarge { limit: 5 })
        );
    }
}
