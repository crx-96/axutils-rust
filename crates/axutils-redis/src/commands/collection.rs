//! 列表与集合命令规格（`LPUSH`/`RPUSH`/`SADD`/`SREM`/`SISMEMBER`/`LRANGE`/`SMEMBERS`）。

use std::marker::PhantomData;

use redis::{FromRedisValue, cmd as redis_cmd};
use serde::{Serialize, de::DeserializeOwned};

use super::{
    CommandSpec, PreparedCommand,
    validation::{decode_collection, validate_key},
};
use crate::{codec, config::RedisLimits, error::RedisError};

/// 单 key 加单个 MessagePack 值标量返回命令规格（`LPUSH`、`RPUSH`、`SADD`、`SREM`、`SISMEMBER`）。
pub(crate) struct KeyEncodedScalarSpec<K, T, O> {
    /// Redis 命令名。
    name: &'static str,
    /// 目标键。
    key: K,
    /// 待编码值。
    value: T,
    /// 标量输出类型标记。
    _marker: PhantomData<fn() -> O>,
}

impl<K, T, O> KeyEncodedScalarSpec<K, T, O> {
    /// 构造单 key MessagePack 标量返回规格。
    pub(crate) const fn new(name: &'static str, key: K, value: T) -> Self {
        Self {
            name,
            key,
            value,
            _marker: PhantomData,
        }
    }
}

impl<K: AsRef<[u8]>, T: Serialize, O: FromRedisValue> CommandSpec
    for KeyEncodedScalarSpec<K, T, O>
{
    type Wire = O;
    type Output = O;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let encoded = codec::encode(&self.value, limits.max_value_bytes)?;
        let mut cmd = redis_cmd(self.name);
        cmd.arg(key).arg(encoded.as_slice());
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}

/// `LRANGE` 列表读取命令规格（含非负闭区间本地项数预检）。
pub(crate) struct LrangeSpec<K, T> {
    /// 列表键。
    key: K,
    /// 起始下标（可为负）。
    start: isize,
    /// 结束下标（含，可为负）。
    stop: isize,
    /// 目标解码类型标记。
    _marker: PhantomData<fn() -> T>,
}

impl<K, T> LrangeSpec<K, T> {
    /// 构造 `LRANGE` 规格。
    pub(crate) const fn new(key: K, start: isize, stop: isize) -> Self {
        Self {
            key,
            start,
            stop,
            _marker: PhantomData,
        }
    }
}

impl<K: AsRef<[u8]>, T: DeserializeOwned> CommandSpec for LrangeSpec<K, T> {
    type Wire = Vec<Vec<u8>>;
    type Output = Vec<T>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        if self.start >= 0 && self.stop >= self.start {
            let count = (self.stop as usize - self.start as usize) + 1;
            if count > limits.max_collection_items {
                return Err(RedisError::CollectionTooLarge {
                    limit: limits.max_collection_items,
                });
            }
        }
        let mut cmd = redis_cmd("LRANGE");
        cmd.arg(key).arg(self.start).arg(self.stop);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        decode_collection(wire, limits)
    }
}

/// `SMEMBERS` 集合全量读取命令规格。
pub(crate) struct SmembersSpec<K, T> {
    /// 集合键。
    key: K,
    /// 目标解码类型标记。
    _marker: PhantomData<fn() -> T>,
}

impl<K, T> SmembersSpec<K, T> {
    /// 构造 `SMEMBERS` 规格。
    pub(crate) const fn new(key: K) -> Self {
        Self {
            key,
            _marker: PhantomData,
        }
    }
}

impl<K: AsRef<[u8]>, T: DeserializeOwned> CommandSpec for SmembersSpec<K, T> {
    type Wire = Vec<Vec<u8>>;
    type Output = Vec<T>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let mut cmd = redis_cmd("SMEMBERS");
        cmd.arg(key);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        decode_collection(wire, limits)
    }
}
