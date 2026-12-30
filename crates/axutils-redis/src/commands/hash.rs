//! 单字段与全量 Hash 命令规格（`HGET`、`HSET`、`HGETALL`、`HDEL`、`HEXISTS`）。

use std::marker::PhantomData;

use redis::{FromRedisValue, cmd as redis_cmd};
use serde::{Serialize, de::DeserializeOwned};

use super::{
    CommandSpec, PreparedCommand,
    validation::{
        HashEntries, HashReply, check_hash_entries, check_value_response, validate_field,
        validate_key,
    },
};
use crate::{codec, config::RedisLimits, error::RedisError};

/// `HGET` MessagePack 命令规格。
pub(crate) struct HgetSpec<K, F, T> {
    /// Hash 键。
    key: K,
    /// Hash 字段。
    field: F,
    /// 目标解码类型标记。
    _marker: PhantomData<fn() -> T>,
}

impl<K, F, T> HgetSpec<K, F, T> {
    /// 构造 `HGET` MessagePack 规格。
    pub(crate) const fn new(key: K, field: F) -> Self {
        Self {
            key,
            field,
            _marker: PhantomData,
        }
    }
}

impl<K: AsRef<[u8]>, F: AsRef<[u8]>, T: DeserializeOwned> CommandSpec for HgetSpec<K, F, T> {
    type Wire = Option<Vec<u8>>;
    type Output = Option<T>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let field = validate_field(&self.field, limits)?;
        let mut cmd = redis_cmd("HGET");
        cmd.arg(key).arg(field);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        wire.map(|bytes| codec::decode(&bytes, limits.max_value_bytes))
            .transpose()
    }
}

/// `HGET` raw 字节命令规格。
pub(crate) struct HgetBytesSpec<K, F> {
    /// Hash 键。
    key: K,
    /// Hash 字段。
    field: F,
}

impl<K, F> HgetBytesSpec<K, F> {
    /// 构造 `HGET` raw 规格。
    pub(crate) const fn new(key: K, field: F) -> Self {
        Self { key, field }
    }
}

impl<K: AsRef<[u8]>, F: AsRef<[u8]>> CommandSpec for HgetBytesSpec<K, F> {
    type Wire = Option<Vec<u8>>;
    type Output = Option<Vec<u8>>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let field = validate_field(&self.field, limits)?;
        let mut cmd = redis_cmd("HGET");
        cmd.arg(key).arg(field);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        wire.map(|bytes| check_value_response(&bytes, limits).map(|()| bytes))
            .transpose()
    }
}

/// 单字段 MessagePack `HSET` 命令规格。
pub(crate) struct HsetSpec<K, F, T> {
    /// Hash 键。
    key: K,
    /// Hash 字段。
    field: F,
    /// 待编码值。
    value: T,
}

impl<K, F, T> HsetSpec<K, F, T> {
    /// 构造单字段 MessagePack `HSET` 规格。
    pub(crate) const fn new(key: K, field: F, value: T) -> Self {
        Self { key, field, value }
    }
}

impl<K: AsRef<[u8]>, F: AsRef<[u8]>, T: Serialize> CommandSpec for HsetSpec<K, F, T> {
    type Wire = u64;
    type Output = u64;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let field = validate_field(&self.field, limits)?;
        let encoded = codec::encode(&self.value, limits.max_value_bytes)?;
        let mut cmd = redis_cmd("HSET");
        cmd.arg(key).arg(field).arg(encoded.as_slice());
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}

/// 单字段 raw 字节 `HSET` 命令规格。
pub(crate) struct HsetBytesSpec<K, F, V> {
    /// Hash 键。
    key: K,
    /// Hash 字段。
    field: F,
    /// 原始字节值。
    value: V,
}

impl<K, F, V> HsetBytesSpec<K, F, V> {
    /// 构造单字段 raw `HSET` 规格。
    pub(crate) const fn new(key: K, field: F, value: V) -> Self {
        Self { key, field, value }
    }
}

impl<K: AsRef<[u8]>, F: AsRef<[u8]>, V: AsRef<[u8]>> CommandSpec for HsetBytesSpec<K, F, V> {
    type Wire = u64;
    type Output = u64;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let field = validate_field(&self.field, limits)?;
        let raw = codec::raw(&self.value, limits.max_value_bytes)?;
        let mut cmd = redis_cmd("HSET");
        cmd.arg(key).arg(field).arg(raw);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}

/// `HGETALL` MessagePack 命令规格。
pub(crate) struct HgetallSpec<K, T> {
    /// Hash 键。
    key: K,
    /// 目标解码类型标记。
    _marker: PhantomData<fn() -> T>,
}

impl<K, T> HgetallSpec<K, T> {
    /// 构造 `HGETALL` MessagePack 规格。
    pub(crate) const fn new(key: K) -> Self {
        Self {
            key,
            _marker: PhantomData,
        }
    }
}

impl<K: AsRef<[u8]>, T: DeserializeOwned> CommandSpec for HgetallSpec<K, T> {
    type Wire = HashReply;
    type Output = Vec<(Vec<u8>, T)>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let mut cmd = redis_cmd("HGETALL");
        cmd.arg(key);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        check_hash_entries(wire.0, limits)?
            .into_iter()
            .map(|(field, bytes)| codec::decode_unchecked(&bytes).map(|val| (field, val)))
            .collect()
    }
}

/// `HGETALL` raw 字节命令规格。
pub(crate) struct HgetallBytesSpec<K> {
    /// Hash 键。
    key: K,
}

impl<K> HgetallBytesSpec<K> {
    /// 构造 `HGETALL` raw 规格。
    pub(crate) const fn new(key: K) -> Self {
        Self { key }
    }
}

impl<K: AsRef<[u8]>> CommandSpec for HgetallBytesSpec<K> {
    type Wire = HashReply;
    type Output = HashEntries;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let mut cmd = redis_cmd("HGETALL");
        cmd.arg(key);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        check_hash_entries(wire.0, limits)
    }
}

/// Hash 双参数标量命令规格（`HDEL`、`HEXISTS`）。
pub(crate) struct HashFieldScalarSpec<K, F, O> {
    /// Redis 命令名。
    name: &'static str,
    /// Hash 键。
    key: K,
    /// Hash 字段。
    field: F,
    /// 输出类型标记。
    _marker: PhantomData<fn() -> O>,
}

impl<K, F, O> HashFieldScalarSpec<K, F, O> {
    /// 构造 `HDEL`/`HEXISTS` 规格。
    pub(crate) const fn new(name: &'static str, key: K, field: F) -> Self {
        Self {
            name,
            key,
            field,
            _marker: PhantomData,
        }
    }
}

impl<K: AsRef<[u8]>, F: AsRef<[u8]>, O: FromRedisValue> CommandSpec
    for HashFieldScalarSpec<K, F, O>
{
    type Wire = O;
    type Output = O;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let field = validate_field(&self.field, limits)?;
        let mut cmd = redis_cmd(self.name);
        cmd.arg(key).arg(field);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}
