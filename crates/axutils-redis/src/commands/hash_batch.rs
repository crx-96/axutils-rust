//! 多字段有界批量 Hash 命令规格（`HMGET`、批量 `HSET` 及其 raw 字节变体）。

use std::marker::PhantomData;

use redis::{Cmd, cmd as redis_cmd};
use serde::{Serialize, de::DeserializeOwned};

use super::{
    CommandSpec, PreparedCommand,
    validation::{add_batch_bytes, check_optional_values, validate_field, validate_key},
};
use crate::{
    codec::{self, LimitedWriter},
    config::RedisLimits,
    error::RedisError,
};

/// `HMGET` MessagePack 批量字段读取命令规格。
pub(crate) struct HmgetSpec<I, K, F, T> {
    /// Hash 键。
    key: K,
    /// Hash 字段迭代器。
    fields: I,
    /// 字段与解码目标类型标记。
    _marker: PhantomData<fn() -> (F, T)>,
}

impl<I, K, F, T> HmgetSpec<I, K, F, T> {
    /// 构造 `HMGET` MessagePack 规格。
    pub(crate) const fn new(key: K, fields: I) -> Self {
        Self {
            key,
            fields,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = F>, K: AsRef<[u8]>, F: AsRef<[u8]>, T: DeserializeOwned> CommandSpec
    for HmgetSpec<I, K, F, T>
{
    type Wire = Vec<Option<Vec<u8>>>;
    type Output = Vec<Option<T>>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        match build_hmget_command(&self.key, self.fields, limits)? {
            Some(cmd) => Ok(PreparedCommand::Send(cmd)),
            None => Ok(PreparedCommand::ShortCircuit(Vec::new())),
        }
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        check_optional_values(wire, limits)?
            .into_iter()
            .map(|value| {
                value
                    .map(|bytes| codec::decode_unchecked(&bytes))
                    .transpose()
            })
            .collect()
    }
}

/// `HMGET` raw 字节批量字段读取命令规格。
pub(crate) struct HmgetBytesSpec<I, K, F> {
    /// Hash 键。
    key: K,
    /// Hash 字段迭代器。
    fields: I,
    /// 字段类型标记。
    _marker: PhantomData<fn() -> F>,
}

impl<I, K, F> HmgetBytesSpec<I, K, F> {
    /// 构造 `HMGET` raw 字节规格。
    pub(crate) const fn new(key: K, fields: I) -> Self {
        Self {
            key,
            fields,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = F>, K: AsRef<[u8]>, F: AsRef<[u8]>> CommandSpec
    for HmgetBytesSpec<I, K, F>
{
    type Wire = Vec<Option<Vec<u8>>>;
    type Output = Vec<Option<Vec<u8>>>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        match build_hmget_command(&self.key, self.fields, limits)? {
            Some(cmd) => Ok(PreparedCommand::Send(cmd)),
            None => Ok(PreparedCommand::ShortCircuit(Vec::new())),
        }
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        check_optional_values(wire, limits)
    }
}

/// 构造有界 `HMGET` 命令：先校验 key，再逐字段施加 `max_batch_items` 与 `max_batch_bytes` 约束。
fn build_hmget_command<I, K, F>(
    key: &K,
    fields: I,
    limits: &RedisLimits,
) -> Result<Option<Cmd>, RedisError>
where
    I: IntoIterator<Item = F>,
    K: AsRef<[u8]>,
    F: AsRef<[u8]>,
{
    let key = validate_key(key, limits)?;
    let mut command: Option<Cmd> = None;
    let mut total = add_batch_bytes(0, key.len(), limits)?;
    for (count, field_value) in fields.into_iter().enumerate() {
        if count >= limits.max_batch_items {
            return Err(RedisError::ValueTooLarge {
                limit: limits.max_batch_items,
            });
        }
        let field = validate_field(&field_value, limits)?;
        total = add_batch_bytes(total, field.len(), limits)?;
        let cmd = command.get_or_insert_with(|| {
            let mut c = redis_cmd("HMGET");
            c.arg(key);
            c
        });
        cmd.arg(field);
    }
    Ok(command)
}

/// 批量 MessagePack `HSET` 命令规格。
pub(crate) struct HsetManySpec<I, K, F, T> {
    /// Hash 键。
    key: K,
    /// 字段-值对迭代器。
    entries: I,
    /// 字段与值类型标记。
    _marker: PhantomData<fn() -> (F, T)>,
}

impl<I, K, F, T> HsetManySpec<I, K, F, T> {
    /// 构造批量 MessagePack `HSET` 规格。
    pub(crate) const fn new(key: K, entries: I) -> Self {
        Self {
            key,
            entries,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = (F, T)>, K: AsRef<[u8]>, F: AsRef<[u8]>, T: Serialize> CommandSpec
    for HsetManySpec<I, K, F, T>
{
    type Wire = u64;
    type Output = u64;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key_value = validate_key(&self.key, limits)?;
        let mut command: Option<Cmd> = None;
        let mut writer = LimitedWriter::new(limits.max_value_bytes);
        let mut total = key_value.len();
        for (count, (field_value, value)) in self.entries.into_iter().enumerate() {
            if count >= limits.max_batch_items {
                return Err(RedisError::ValueTooLarge {
                    limit: limits.max_batch_items,
                });
            }
            let field_value = validate_field(&field_value, limits)?;
            let encoded = writer.encode_into(&value)?;
            total = add_batch_bytes(total, field_value.len(), limits)?;
            total = add_batch_bytes(total, encoded.len(), limits)?;
            command
                .get_or_insert_with(|| {
                    let mut cmd = redis_cmd("HSET");
                    cmd.arg(key_value);
                    cmd
                })
                .arg(field_value)
                .arg(encoded);
        }
        match command {
            Some(cmd) => Ok(PreparedCommand::Send(cmd)),
            None => Ok(PreparedCommand::ShortCircuit(0)),
        }
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}

/// 批量 raw 字节 `HSET` 命令规格。
pub(crate) struct HsetManyBytesSpec<I, K, F, V> {
    /// Hash 键。
    key: K,
    /// 字段-原始值对迭代器。
    entries: I,
    /// 字段与值类型标记。
    _marker: PhantomData<fn() -> (F, V)>,
}

impl<I, K, F, V> HsetManyBytesSpec<I, K, F, V> {
    /// 构造批量 raw `HSET` 规格。
    pub(crate) const fn new(key: K, entries: I) -> Self {
        Self {
            key,
            entries,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = (F, V)>, K: AsRef<[u8]>, F: AsRef<[u8]>, V: AsRef<[u8]>> CommandSpec
    for HsetManyBytesSpec<I, K, F, V>
{
    type Wire = u64;
    type Output = u64;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key_value = validate_key(&self.key, limits)?;
        let mut command: Option<Cmd> = None;
        let mut total = key_value.len();
        for (count, (field_value, value)) in self.entries.into_iter().enumerate() {
            if count >= limits.max_batch_items {
                return Err(RedisError::ValueTooLarge {
                    limit: limits.max_batch_items,
                });
            }
            let field_value = validate_field(&field_value, limits)?;
            let raw = codec::raw(&value, limits.max_value_bytes)?;
            total = add_batch_bytes(total, field_value.len(), limits)?;
            total = add_batch_bytes(total, raw.len(), limits)?;
            command
                .get_or_insert_with(|| {
                    let mut cmd = redis_cmd("HSET");
                    cmd.arg(key_value);
                    cmd
                })
                .arg(field_value)
                .arg(raw);
        }
        match command {
            Some(cmd) => Ok(PreparedCommand::Send(cmd)),
            None => Ok(PreparedCommand::ShortCircuit(0)),
        }
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}
