//! 多 key 批量操作命令规格（`DEL`、`MGET`、`MSET` 及其 raw 字节变体）。

use std::marker::PhantomData;

use redis::{Cmd, cmd as redis_cmd};
use serde::{Serialize, de::DeserializeOwned};

use super::{
    CommandSpec, PreparedCommand,
    validation::{
        add_batch_bytes, build_keys_command, check_key_slots, check_optional_values,
        command_key_args, validate_key,
    },
};
use crate::{
    codec::{self, LimitedWriter},
    config::RedisLimits,
    error::RedisError,
};

/// 多 key 批量删除命令规格（`DEL k1 k2 ...`）。
pub(crate) struct DeleteManySpec<I, K> {
    /// 待删除键迭代器。
    keys: I,
    /// 键元素类型标记。
    _marker: PhantomData<fn() -> K>,
}

impl<I, K> DeleteManySpec<I, K> {
    /// 构造批量删除规格。
    pub(crate) const fn new(keys: I) -> Self {
        Self {
            keys,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = K>, K: AsRef<[u8]>> CommandSpec for DeleteManySpec<I, K> {
    type Wire = u64;
    type Output = u64;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        match build_keys_command("DEL", self.keys, limits)? {
            Some(cmd) => Ok(PreparedCommand::Send(cmd)),
            None => Ok(PreparedCommand::ShortCircuit(0)),
        }
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}

/// 批量读取 MessagePack 值命令规格（`MGET`）。
pub(crate) struct MgetSpec<I, K, T> {
    /// 键迭代器。
    keys: I,
    /// 键与目标值类型标记。
    _marker: PhantomData<fn() -> (K, T)>,
}

impl<I, K, T> MgetSpec<I, K, T> {
    /// 构造 MessagePack `MGET` 规格。
    pub(crate) const fn new(keys: I) -> Self {
        Self {
            keys,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = K>, K: AsRef<[u8]>, T: DeserializeOwned> CommandSpec
    for MgetSpec<I, K, T>
{
    type Wire = Vec<Option<Vec<u8>>>;
    type Output = Vec<Option<T>>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        match build_keys_command("MGET", self.keys, limits)? {
            Some(cmd) => Ok(PreparedCommand::Send(cmd)),
            None => Ok(PreparedCommand::ShortCircuit(Vec::new())),
        }
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        // 先校验全量单值与累计响应字节预算，再逐项反序列化，确保同步与异步错误优先级一致。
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

/// 批量读取 raw 字节命令规格（`MGET` bytes）。
pub(crate) struct MgetBytesSpec<I, K> {
    /// 键迭代器。
    keys: I,
    /// 键类型标记。
    _marker: PhantomData<fn() -> K>,
}

impl<I, K> MgetBytesSpec<I, K> {
    /// 构造 raw 字节 `MGET` 规格。
    pub(crate) const fn new(keys: I) -> Self {
        Self {
            keys,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = K>, K: AsRef<[u8]>> CommandSpec for MgetBytesSpec<I, K> {
    type Wire = Vec<Option<Vec<u8>>>;
    type Output = Vec<Option<Vec<u8>>>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        match build_keys_command("MGET", self.keys, limits)? {
            Some(cmd) => Ok(PreparedCommand::Send(cmd)),
            None => Ok(PreparedCommand::ShortCircuit(Vec::new())),
        }
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        check_optional_values(wire, limits)
    }
}

/// 批量写入 MessagePack 值命令规格（`MSET`）。
pub(crate) struct MsetSpec<I, K, T> {
    /// 键值对迭代器。
    entries: I,
    /// 键与值类型标记。
    _marker: PhantomData<fn() -> (K, T)>,
}

impl<I, K, T> MsetSpec<I, K, T> {
    /// 构造 MessagePack `MSET` 规格。
    pub(crate) const fn new(entries: I) -> Self {
        Self {
            entries,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = (K, T)>, K: AsRef<[u8]>, T: Serialize> CommandSpec
    for MsetSpec<I, K, T>
{
    type Wire = ();
    type Output = ();

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let mut command: Option<Cmd> = None;
        let mut writer = LimitedWriter::new(limits.max_value_bytes);
        let mut total = 0usize;
        for (count, (key_value, value)) in self.entries.into_iter().enumerate() {
            if count >= limits.max_batch_items {
                return Err(RedisError::ValueTooLarge {
                    limit: limits.max_batch_items,
                });
            }
            let key_value = validate_key(&key_value, limits)?;
            let encoded = writer.encode_into(&value)?;
            total = add_batch_bytes(total, key_value.len(), limits)?;
            total = add_batch_bytes(total, encoded.len(), limits)?;
            command
                .get_or_insert_with(|| redis_cmd("MSET"))
                .arg(key_value)
                .arg(encoded);
        }
        let Some(command) = command else {
            return Ok(PreparedCommand::ShortCircuit(()));
        };
        // 仅按步长 2 提取 key，避免 value 中的 `{...}` 干扰 Cluster 槽位计算。
        check_key_slots(command_key_args(&command, 2), limits)?;
        Ok(PreparedCommand::Send(command))
    }

    fn decode((): Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(())
    }
}

/// 批量写入 raw 字节命令规格（`MSET` bytes）。
pub(crate) struct MsetBytesSpec<I, K, V> {
    /// 键值对迭代器。
    entries: I,
    /// 键与值类型标记。
    _marker: PhantomData<fn() -> (K, V)>,
}

impl<I, K, V> MsetBytesSpec<I, K, V> {
    /// 构造 raw 字节 `MSET` 规格。
    pub(crate) const fn new(entries: I) -> Self {
        Self {
            entries,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = (K, V)>, K: AsRef<[u8]>, V: AsRef<[u8]>> CommandSpec
    for MsetBytesSpec<I, K, V>
{
    type Wire = ();
    type Output = ();

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let mut command: Option<Cmd> = None;
        let mut total = 0usize;
        for (count, (key_value, value)) in self.entries.into_iter().enumerate() {
            if count >= limits.max_batch_items {
                return Err(RedisError::ValueTooLarge {
                    limit: limits.max_batch_items,
                });
            }
            let key_value = validate_key(&key_value, limits)?;
            let raw = codec::raw(&value, limits.max_value_bytes)?;
            total = add_batch_bytes(total, key_value.len(), limits)?;
            total = add_batch_bytes(total, raw.len(), limits)?;
            command
                .get_or_insert_with(|| redis_cmd("MSET"))
                .arg(key_value)
                .arg(raw);
        }
        let Some(command) = command else {
            return Ok(PreparedCommand::ShortCircuit(()));
        };
        check_key_slots(command_key_args(&command, 2), limits)?;
        Ok(PreparedCommand::Send(command))
    }

    fn decode((): Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(())
    }
}
