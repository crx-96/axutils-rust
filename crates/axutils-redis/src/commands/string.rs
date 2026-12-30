//! 单 key 字符串读写（`GET`/`SET`/`SET ... PX/NX`）与单键租约锁获取命令规格。

use std::{marker::PhantomData, time::Duration};

use redis::{Cmd, cmd as redis_cmd};
use serde::{Serialize, de::DeserializeOwned};

use super::{
    CommandSpec, PreparedCommand,
    validation::{check_value_response, validate_key},
};
use crate::{codec, config::RedisLimits, error::RedisError, transaction::duration_millis};

/// 单 key 返回可选 MessagePack 值的命令规格（`GET` / `LPOP` / `RPOP`）。
pub(crate) struct KeyGetEncodedSpec<K, T> {
    /// Redis 命令名。
    name: &'static str,
    /// 目标键。
    key: K,
    /// 目标解码类型标记。
    _marker: PhantomData<fn() -> T>,
}

impl<K, T> KeyGetEncodedSpec<K, T> {
    /// 构造单 key MessagePack 读取规格。
    pub(crate) const fn new(name: &'static str, key: K) -> Self {
        Self {
            name,
            key,
            _marker: PhantomData,
        }
    }
}

impl<K: AsRef<[u8]>, T: DeserializeOwned> CommandSpec for KeyGetEncodedSpec<K, T> {
    type Wire = Option<Vec<u8>>;
    type Output = Option<T>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let mut cmd = redis_cmd(self.name);
        cmd.arg(key);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        wire.map(|bytes| codec::decode(&bytes, limits.max_value_bytes))
            .transpose()
    }
}

/// 单 key 返回可选 raw 字节的命令规格（`GET` bytes）。
pub(crate) struct KeyGetBytesSpec<K> {
    /// Redis 命令名。
    name: &'static str,
    /// 目标键。
    key: K,
}

impl<K> KeyGetBytesSpec<K> {
    /// 构造单 key raw 读取规格。
    pub(crate) const fn new(name: &'static str, key: K) -> Self {
        Self { name, key }
    }
}

impl<K: AsRef<[u8]>> CommandSpec for KeyGetBytesSpec<K> {
    type Wire = Option<Vec<u8>>;
    type Output = Option<Vec<u8>>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let mut cmd = redis_cmd(self.name);
        cmd.arg(key);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        wire.map(|bytes| check_value_response(&bytes, limits).map(|()| bytes))
            .transpose()
    }
}

/// 带可选 `PX` 与 `NX` 选项的 MessagePack `SET` 命令规格。
pub(crate) struct SetEncodedSpec<K, T> {
    /// 目标键。
    key: K,
    /// 待序列化值。
    value: T,
    /// 可选毫秒 TTL。
    ttl: Option<Duration>,
    /// 是否启用 `NX` 条件写入。
    nx: bool,
}

impl<K, T> SetEncodedSpec<K, T> {
    /// 构造 MessagePack `SET` 规格。
    pub(crate) const fn new(key: K, value: T, ttl: Option<Duration>, nx: bool) -> Self {
        Self {
            key,
            value,
            ttl,
            nx,
        }
    }
}

impl<K: AsRef<[u8]>, T: Serialize> CommandSpec for SetEncodedSpec<K, T> {
    type Wire = ();
    type Output = ();

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let encoded = codec::encode(&self.value, limits.max_value_bytes)?;
        let millis = self.ttl.map(duration_millis).transpose()?;
        Ok(PreparedCommand::Send(build_set_cmd(
            key, &encoded, millis, self.nx,
        )))
    }

    fn decode((): Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(())
    }
}

/// 带 `NX` 布尔结果的 MessagePack `SET ... NX` 命令规格。
pub(crate) struct SetNxEncodedSpec<K, T> {
    /// 目标键。
    key: K,
    /// 待序列化值。
    value: T,
    /// 可选毫秒 TTL。
    ttl: Option<Duration>,
}

impl<K, T> SetNxEncodedSpec<K, T> {
    /// 构造 MessagePack `SET ... NX` 规格。
    pub(crate) const fn new(key: K, value: T, ttl: Option<Duration>) -> Self {
        Self { key, value, ttl }
    }
}

impl<K: AsRef<[u8]>, T: Serialize> CommandSpec for SetNxEncodedSpec<K, T> {
    type Wire = Option<String>;
    type Output = bool;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let encoded = codec::encode(&self.value, limits.max_value_bytes)?;
        let millis = self.ttl.map(duration_millis).transpose()?;
        Ok(PreparedCommand::Send(build_set_cmd(
            key, &encoded, millis, true,
        )))
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire.is_some())
    }
}

/// 带可选 `PX` 的 raw 字节 `SET` 命令规格。
pub(crate) struct SetBytesSpec<K, V> {
    /// 目标键。
    key: K,
    /// 原始字节值。
    value: V,
    /// 可选毫秒 TTL。
    ttl: Option<Duration>,
}

impl<K, V> SetBytesSpec<K, V> {
    /// 构造 raw 字节 `SET` 规格。
    pub(crate) const fn new(key: K, value: V, ttl: Option<Duration>) -> Self {
        Self { key, value, ttl }
    }
}

impl<K: AsRef<[u8]>, V: AsRef<[u8]>> CommandSpec for SetBytesSpec<K, V> {
    type Wire = ();
    type Output = ();

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let raw = codec::raw(&self.value, limits.max_value_bytes)?;
        let millis = self.ttl.map(duration_millis).transpose()?;
        Ok(PreparedCommand::Send(build_set_cmd(
            key, raw, millis, false,
        )))
    }

    fn decode((): Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(())
    }
}

/// 带 `NX` 布尔结果的 raw 字节 `SET ... NX` 命令规格。
pub(crate) struct SetBytesNxSpec<K, V> {
    /// 目标键。
    key: K,
    /// 原始字节值。
    value: V,
    /// 可选毫秒 TTL。
    ttl: Option<Duration>,
}

impl<K, V> SetBytesNxSpec<K, V> {
    /// 构造 raw 字节 `SET ... NX` 规格。
    pub(crate) const fn new(key: K, value: V, ttl: Option<Duration>) -> Self {
        Self { key, value, ttl }
    }
}

impl<K: AsRef<[u8]>, V: AsRef<[u8]>> CommandSpec for SetBytesNxSpec<K, V> {
    type Wire = Option<String>;
    type Output = bool;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let raw = codec::raw(&self.value, limits.max_value_bytes)?;
        let millis = self.ttl.map(duration_millis).transpose()?;
        Ok(PreparedCommand::Send(build_set_cmd(key, raw, millis, true)))
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire.is_some())
    }
}

/// 单键租约锁获取命令规格（`SET key token PX ttl NX`）。
pub(crate) struct LockAcquireSpec<'a> {
    /// 已校验的锁键字节切片。
    key: &'a [u8],
    /// 32 字节密码学安全随机 token。
    token: &'a [u8],
    /// 毫秒级租约 TTL。
    ttl_millis: i64,
}

impl<'a> LockAcquireSpec<'a> {
    /// 构造锁获取规格。
    pub(crate) const fn new(key: &'a [u8], token: &'a [u8], ttl_millis: i64) -> Self {
        Self {
            key,
            token,
            ttl_millis,
        }
    }
}

impl CommandSpec for LockAcquireSpec<'_> {
    type Wire = Option<String>;
    type Output = bool;

    fn validate_and_encode(
        self,
        _limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        Ok(PreparedCommand::Send(build_set_cmd(
            self.key,
            self.token,
            Some(self.ttl_millis),
            true,
        )))
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire.is_some())
    }
}

/// 装配带可选 `PX`/`NX` 选项的 `SET` 命令。
fn build_set_cmd(key: &[u8], value: &[u8], ttl_millis: Option<i64>, nx: bool) -> Cmd {
    let mut cmd = redis_cmd("SET");
    cmd.arg(key).arg(value);
    if let Some(millis) = ttl_millis {
        cmd.arg("PX").arg(millis);
    }
    if nx {
        cmd.arg("NX");
    }
    cmd
}
