//! Redis 命令层的输入校验、Cluster 哈希槽检查、响应预算护栏与通用回复解码辅助。

#[cfg(feature = "cluster")]
use redis::cluster_routing::Slot;
use redis::{Arg, Cmd, FromRedisValue, ParsingError, Value, cmd as redis_cmd};
use serde::de::DeserializeOwned;

use crate::{codec, config::RedisLimits, error::RedisError};

/// 原始二进制 Hash 键值对列表（保留 Redis 返回顺序，不排序、不合并同名 field）。
pub(crate) type HashEntries = Vec<(Vec<u8>, Vec<u8>)>;

/// `HGETALL` 的线协议回复包装：在驱动层验证回复形状，避免协议错误被误判为本地预算错误。
pub(crate) struct HashReply(pub(super) HashEntries);

impl FromRedisValue for HashReply {
    /// 仅接受 RESP2 偶数长度数组与 RESP3 Map，严格要求 field/value 均为 BulkString。
    fn from_redis_value(reply: Value) -> Result<Self, ParsingError> {
        let entries = match without_attributes(reply) {
            Value::Map(pairs) => pairs.into_iter().map(hash_pair).collect::<Result<_, _>>()?,
            Value::Array(items) if items.len().is_multiple_of(2) => {
                let mut items = items.into_iter();
                let mut entries = Vec::with_capacity(items.len() / 2);
                while let (Some(field), Some(value)) = (items.next(), items.next()) {
                    entries.push(hash_pair((field, value))?);
                }
                entries
            }
            _ => return Err(ParsingError::from("invalid HGETALL reply shape")),
        };
        Ok(Self(entries))
    }
}

/// 剥离 RESP3 外层属性元数据包装。
fn without_attributes(mut reply: Value) -> Value {
    while let Value::Attribute { data, .. } = reply {
        reply = *data;
    }
    reply
}

/// 提取原始二进制 field/value 对，拒绝将整数或 null 隐式转为字节。
fn hash_pair((field, value): (Value, Value)) -> Result<(Vec<u8>, Vec<u8>), ParsingError> {
    match (without_attributes(field), without_attributes(value)) {
        (Value::BulkString(field), Value::BulkString(value)) => Ok((field, value)),
        _ => Err(ParsingError::from("expected HGETALL bulk strings")),
    }
}

/// 校验非空 key 并返回原借用切片。
pub(crate) fn validate_key<'a, K: AsRef<[u8]> + ?Sized>(
    value: &'a K,
    limits: &RedisLimits,
) -> Result<&'a [u8], RedisError> {
    let slice = value.as_ref();
    if slice.is_empty() || slice.len() > limits.max_key_bytes {
        return Err(RedisError::InvalidKey);
    }
    Ok(slice)
}

/// 校验非空 Hash field 并返回原借用切片。
pub(super) fn validate_field<'a, F: AsRef<[u8]> + ?Sized>(
    value: &'a F,
    limits: &RedisLimits,
) -> Result<&'a [u8], RedisError> {
    let slice = value.as_ref();
    if slice.is_empty() || slice.len() > limits.max_key_bytes {
        return Err(RedisError::InvalidField);
    }
    Ok(slice)
}

/// 在 Cluster 模式下验证多 key 命令的所有 key 落在同一个 hash slot。
pub(crate) fn check_key_slots<'a>(
    keys: impl IntoIterator<Item = &'a [u8]>,
    limits: &RedisLimits,
) -> Result<(), RedisError> {
    #[cfg(feature = "cluster")]
    if limits.is_cluster {
        let mut slots = keys.into_iter().map(Slot::for_key);
        if slots
            .next()
            .is_some_and(|first| slots.any(|slot| slot != first))
        {
            return Err(RedisError::CrossSlot);
        }
    }
    #[cfg(not(feature = "cluster"))]
    let _ = (keys, limits);
    Ok(())
}

/// 按固定步长提取已装配命令中的 key 字节切片，供 Cluster 跨槽校验复用。
pub(super) fn command_key_args(command: &Cmd, step: usize) -> impl Iterator<Item = &[u8]> {
    command
        .args_iter()
        .skip(1)
        .step_by(step)
        .filter_map(|arg| match arg {
            Arg::Simple(bytes) => Some(bytes),
            _ => None,
        })
}

/// 带溢出保护的批量输入字节累加。
pub(crate) fn add_batch_bytes(
    current: usize,
    additional: usize,
    limits: &RedisLimits,
) -> Result<usize, RedisError> {
    let total = current
        .checked_add(additional)
        .ok_or(RedisError::ValueTooLarge {
            limit: limits.max_batch_bytes,
        })?;
    if total > limits.max_batch_bytes {
        return Err(RedisError::ValueTooLarge {
            limit: limits.max_batch_bytes,
        });
    }
    Ok(total)
}

/// 检查单值响应字节上限。
pub(super) fn check_value_response(bytes: &[u8], limits: &RedisLimits) -> Result<(), RedisError> {
    if bytes.len() > limits.max_value_bytes {
        Err(RedisError::ValueTooLarge {
            limit: limits.max_value_bytes,
        })
    } else {
        Ok(())
    }
}

/// 累加多项响应字节（优先保持单值超限错误）。
pub(crate) fn add_response_bytes(
    current: usize,
    bytes: &[u8],
    limits: &RedisLimits,
) -> Result<usize, RedisError> {
    check_value_response(bytes, limits)?;
    add_response_part(current, bytes.len(), limits)
}

/// 仅累加字节长度至总响应预算（供已通过 key 预算校验的 Hash field 使用）。
fn add_response_part(
    current: usize,
    bytes: usize,
    limits: &RedisLimits,
) -> Result<usize, RedisError> {
    let total = current
        .checked_add(bytes)
        .ok_or(RedisError::ResponseTooLarge {
            limit: limits.max_response_bytes,
        })?;
    if total > limits.max_response_bytes {
        return Err(RedisError::ResponseTooLarge {
            limit: limits.max_response_bytes,
        });
    }
    Ok(total)
}

/// 检查所有存在值的单值与累计响应字节预算并原样返回。
pub(super) fn check_optional_values(
    values: Vec<Option<Vec<u8>>>,
    limits: &RedisLimits,
) -> Result<Vec<Option<Vec<u8>>>, RedisError> {
    let mut response_bytes = 0;
    for bytes in values.iter().flatten() {
        response_bytes = add_response_bytes(response_bytes, bytes, limits)?;
    }
    Ok(values)
}

/// 检查 HGETALL 返回的项数、field 合法性与累计响应字节预算。
pub(super) fn check_hash_entries(
    entries: HashEntries,
    limits: &RedisLimits,
) -> Result<HashEntries, RedisError> {
    if entries.len() > limits.max_collection_items {
        return Err(RedisError::CollectionTooLarge {
            limit: limits.max_collection_items,
        });
    }
    let mut response_bytes = 0;
    for (field, value) in &entries {
        if field.is_empty() || field.len() > limits.max_key_bytes {
            return Err(RedisError::InvalidField);
        }
        response_bytes = add_response_part(response_bytes, field.len(), limits)?;
        response_bytes = add_response_bytes(response_bytes, value, limits)?;
    }
    Ok(entries)
}

/// 检查集合/列表返回项数、单值与总响应字节后逐项解码 MessagePack。
pub(super) fn decode_collection<T: DeserializeOwned>(
    values: Vec<Vec<u8>>,
    limits: &RedisLimits,
) -> Result<Vec<T>, RedisError> {
    if values.len() > limits.max_collection_items {
        return Err(RedisError::CollectionTooLarge {
            limit: limits.max_collection_items,
        });
    }
    let mut response_bytes = 0;
    values
        .into_iter()
        .map(|bytes| {
            response_bytes = add_response_bytes(response_bytes, &bytes, limits)?;
            codec::decode_unchecked(&bytes)
        })
        .collect()
}

/// 构造多 key 命令（`DEL` / `MGET`）；空输入返回 `Ok(None)`，发送前校验 Cluster 同槽。
pub(super) fn build_keys_command<I, K>(
    name: &'static str,
    keys: I,
    limits: &RedisLimits,
) -> Result<Option<Cmd>, RedisError>
where
    I: IntoIterator<Item = K>,
    K: AsRef<[u8]>,
{
    let mut command: Option<Cmd> = None;
    let mut total = 0usize;
    for (count, key_value) in keys.into_iter().enumerate() {
        if count >= limits.max_batch_items {
            return Err(RedisError::ValueTooLarge {
                limit: limits.max_batch_items,
            });
        }
        let key_value = validate_key(&key_value, limits)?;
        total = add_batch_bytes(total, key_value.len(), limits)?;
        command
            .get_or_insert_with(|| redis_cmd(name))
            .arg(key_value);
    }
    let Some(command) = command else {
        return Ok(None);
    };
    check_key_slots(command_key_args(&command, 1), limits)?;
    Ok(Some(command))
}
