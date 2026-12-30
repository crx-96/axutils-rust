//! 单 key 标量、计数器、TTL 过期与探活命令规格。

use std::{marker::PhantomData, time::Duration};

use redis::{FromRedisValue, cmd as redis_cmd};

use super::{CommandSpec, PreparedCommand, validation::validate_key};
use crate::{
    config::RedisLimits,
    error::RedisError,
    transaction::{duration_millis, duration_seconds},
};

/// 单 key 标量返回命令规格（`DEL`、`EXISTS`、`HLEN`、`PERSIST`、`TTL`、`PTTL`）。
pub(crate) struct KeyScalarSpec<K, O> {
    /// Redis 命令名。
    name: &'static str,
    /// 目标键。
    key: K,
    /// 标量输出类型标记。
    _marker: PhantomData<fn() -> O>,
}

impl<K, O> KeyScalarSpec<K, O> {
    /// 构造单 key 标量返回规格。
    pub(crate) const fn new(name: &'static str, key: K) -> Self {
        Self {
            name,
            key,
            _marker: PhantomData,
        }
    }
}

impl<K: AsRef<[u8]>, O: FromRedisValue> CommandSpec for KeyScalarSpec<K, O> {
    type Wire = O;
    type Output = O;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let mut cmd = redis_cmd(self.name);
        cmd.arg(key);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}

/// 单 key 加整数参数标量返回命令规格（`INCRBY`、`DECRBY`）。
pub(crate) struct KeyIntSpec<K, O> {
    /// Redis 命令名。
    name: &'static str,
    /// 目标键。
    key: K,
    /// 整型参数值。
    argument: i64,
    /// 输出类型标记。
    _marker: PhantomData<fn() -> O>,
}

impl<K, O> KeyIntSpec<K, O> {
    /// 构造单 key 整型参数规格。
    pub(crate) const fn new(name: &'static str, key: K, argument: i64) -> Self {
        Self {
            name,
            key,
            argument,
            _marker: PhantomData,
        }
    }
}

impl<K: AsRef<[u8]>, O: FromRedisValue> CommandSpec for KeyIntSpec<K, O> {
    type Wire = O;
    type Output = O;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let mut cmd = redis_cmd(self.name);
        cmd.arg(key).arg(self.argument);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}

/// 单 key 过期时间命令规格（`EXPIRE` 秒级 / `PEXPIRE` 毫秒级）。
pub(crate) struct KeyExpireSpec<K> {
    /// 目标键。
    key: K,
    /// 过期时长。
    ttl: Duration,
    /// `true` 表示 `PEXPIRE`（毫秒），`false` 表示 `EXPIRE`（秒）。
    millis: bool,
}

impl<K> KeyExpireSpec<K> {
    /// 构造 `EXPIRE` / `PEXPIRE` 规格。
    pub(crate) const fn new(key: K, ttl: Duration, millis: bool) -> Self {
        Self { key, ttl, millis }
    }
}

impl<K: AsRef<[u8]>> CommandSpec for KeyExpireSpec<K> {
    type Wire = bool;
    type Output = bool;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let (name, amount) = if self.millis {
            ("PEXPIRE", duration_millis(self.ttl)?)
        } else {
            ("EXPIRE", duration_seconds(self.ttl)?)
        };
        let mut cmd = redis_cmd(name);
        cmd.arg(key).arg(amount);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}

/// `PING` 探活命令规格。
pub(crate) struct PingSpec;

impl CommandSpec for PingSpec {
    type Wire = String;
    type Output = String;

    fn validate_and_encode(
        self,
        _limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        Ok(PreparedCommand::Send(redis_cmd("PING")))
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}
