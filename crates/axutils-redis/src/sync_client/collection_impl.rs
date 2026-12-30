//! [`RedisClient`] 的 TTL、计数器、列表、集合与探活同步命令实现。

use std::time::Duration;

use serde::{Serialize, de::DeserializeOwned};

use super::RedisClient;
use crate::{
    commands::{
        KeyEncodedScalarSpec, KeyExpireSpec, KeyGetEncodedSpec, KeyIntSpec, KeyScalarSpec,
        LrangeSpec, PingSpec, SmembersSpec,
    },
    error::RedisError,
};

impl RedisClient {
    // =========================================================================
    // TTL、计数器、列表、集合与探活（19 类命令）
    // =========================================================================

    /// 以秒为单位设置 key 的 TTL，返回 key 是否存在。
    pub fn expire<K: AsRef<[u8]>>(&self, key_value: K, ttl: Duration) -> Result<bool, RedisError> {
        self.run_spec(KeyExpireSpec::new(key_value, ttl, false))
    }

    /// 以毫秒为单位设置 key 的 TTL，返回 key 是否存在。
    pub fn pexpire<K: AsRef<[u8]>>(&self, key_value: K, ttl: Duration) -> Result<bool, RedisError> {
        self.run_spec(KeyExpireSpec::new(key_value, ttl, true))
    }

    /// 移除 key 的过期时间，返回是否生效。
    pub fn persist<K: AsRef<[u8]>>(&self, key_value: K) -> Result<bool, RedisError> {
        self.run_spec(KeyScalarSpec::new("PERSIST", key_value))
    }

    /// 返回 key 剩余 TTL 秒数（`-1` 无过期，`-2` 不存在）。
    pub fn ttl<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.run_spec(KeyScalarSpec::new("TTL", key_value))
    }

    /// 返回 key 剩余 TTL 毫秒数（`-1` 无过期，`-2` 不存在）。
    pub fn pttl<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.run_spec(KeyScalarSpec::new("PTTL", key_value))
    }

    /// 将 key 作为 Redis 原生十进制整数加一。
    pub fn incr<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.incr_by(key_value, 1)
    }

    /// 将 key 作为 Redis 原生十进制整数增加指定值。
    pub fn incr_by<K: AsRef<[u8]>>(&self, key_value: K, amount: i64) -> Result<i64, RedisError> {
        self.run_spec(KeyIntSpec::new("INCRBY", key_value, amount))
    }

    /// 将 key 作为 Redis 原生十进制整数减一。
    pub fn decr<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.decr_by(key_value, 1)
    }

    /// 将 key 作为 Redis 原生十进制整数减少指定值。
    pub fn decr_by<K: AsRef<[u8]>>(&self, key_value: K, amount: i64) -> Result<i64, RedisError> {
        self.run_spec(KeyIntSpec::new("DECRBY", key_value, amount))
    }

    /// 从列表左侧压入 MessagePack 值，返回列表新长度。
    pub fn lpush<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("LPUSH", key_value, value))
    }

    /// 从列表右侧压入 MessagePack 值，返回列表新长度。
    pub fn rpush<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("RPUSH", key_value, value))
    }

    /// 从列表左侧弹出一个 MessagePack 值。
    pub fn lpop<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(KeyGetEncodedSpec::new("LPOP", key_value))
    }

    /// 从列表右侧弹出一个 MessagePack 值。
    pub fn rpop<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(KeyGetEncodedSpec::new("RPOP", key_value))
    }

    /// 按闭区间读取列表中的 MessagePack 元素。
    pub fn lrange<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
        start: isize,
        stop: isize,
    ) -> Result<Vec<T>, RedisError> {
        self.run_spec(LrangeSpec::new(key_value, start, stop))
    }

    /// 向集合加入 MessagePack 成员，返回新增成员数量。
    pub fn sadd<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("SADD", key_value, value))
    }

    /// 从集合移除 MessagePack 成员，返回实际移除数量。
    pub fn srem<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("SREM", key_value, value))
    }

    /// 判断集合是否包含给定 MessagePack 成员。
    pub fn sismember<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<bool, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("SISMEMBER", key_value, value))
    }

    /// 读取集合全部 MessagePack 成员（不保证返回顺序）。
    pub fn smembers<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Vec<T>, RedisError> {
        self.run_spec(SmembersSpec::new(key_value))
    }

    /// 发送 `PING` 探活命令并返回服务端响应。
    pub fn ping(&self) -> Result<String, RedisError> {
        self.run_spec(PingSpec)
    }
}
