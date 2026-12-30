//! [`AsyncRedisClient`] 的 TTL、计数器、列表、集合与探活异步命令实现。

use std::time::Duration;

use serde::{Serialize, de::DeserializeOwned};

use super::AsyncRedisClient;
use crate::{
    commands::{
        KeyEncodedScalarSpec, KeyExpireSpec, KeyGetEncodedSpec, KeyIntSpec, KeyScalarSpec,
        LrangeSpec, PingSpec, SmembersSpec,
    },
    error::RedisError,
};

impl AsyncRedisClient {
    // =========================================================================
    // TTL、计数器、列表、集合与探活（19 类命令）
    // =========================================================================

    /// 异步以秒为单位设置 key 的 TTL，返回 key 是否存在。
    pub async fn expire<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        ttl: Duration,
    ) -> Result<bool, RedisError> {
        self.run_spec(KeyExpireSpec::new(key_value, ttl, false))
            .await
    }

    /// 异步以毫秒为单位设置 key 的 TTL，返回 key 是否存在。
    pub async fn pexpire<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        ttl: Duration,
    ) -> Result<bool, RedisError> {
        self.run_spec(KeyExpireSpec::new(key_value, ttl, true))
            .await
    }

    /// 异步移除 key 的过期时间，返回是否生效。
    pub async fn persist<K: AsRef<[u8]>>(&self, key_value: K) -> Result<bool, RedisError> {
        self.run_spec(KeyScalarSpec::new("PERSIST", key_value))
            .await
    }

    /// 异步返回 key 剩余 TTL 秒数（`-1` 无过期，`-2` 不存在）。
    pub async fn ttl<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.run_spec(KeyScalarSpec::new("TTL", key_value)).await
    }

    /// 异步返回 key 剩余 TTL 毫秒数（`-1` 无过期，`-2` 不存在）。
    pub async fn pttl<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.run_spec(KeyScalarSpec::new("PTTL", key_value)).await
    }

    /// 异步将 key 作为 Redis 原生十进制整数加一。
    pub async fn incr<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.incr_by(key_value, 1).await
    }

    /// 异步将 key 作为 Redis 原生十进制整数增加指定值。
    pub async fn incr_by<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        amount: i64,
    ) -> Result<i64, RedisError> {
        self.run_spec(KeyIntSpec::new("INCRBY", key_value, amount))
            .await
    }

    /// 异步将 key 作为 Redis 原生十进制整数减一。
    pub async fn decr<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.decr_by(key_value, 1).await
    }

    /// 异步将 key 作为 Redis 原生十进制整数减少指定值。
    pub async fn decr_by<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        amount: i64,
    ) -> Result<i64, RedisError> {
        self.run_spec(KeyIntSpec::new("DECRBY", key_value, amount))
            .await
    }

    /// 异步从列表左侧压入 MessagePack 值，返回列表新长度。
    pub async fn lpush<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("LPUSH", key_value, value))
            .await
    }

    /// 异步从列表右侧压入 MessagePack 值，返回列表新长度。
    pub async fn rpush<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("RPUSH", key_value, value))
            .await
    }

    /// 异步从列表左侧弹出一个 MessagePack 值。
    pub async fn lpop<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(KeyGetEncodedSpec::new("LPOP", key_value))
            .await
    }

    /// 异步从列表右侧弹出一个 MessagePack 值。
    pub async fn rpop<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(KeyGetEncodedSpec::new("RPOP", key_value))
            .await
    }

    /// 异步按闭区间读取列表中的 MessagePack 元素。
    pub async fn lrange<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
        start: isize,
        stop: isize,
    ) -> Result<Vec<T>, RedisError> {
        self.run_spec(LrangeSpec::new(key_value, start, stop)).await
    }

    /// 异步向集合加入 MessagePack 成员，返回新增成员数量。
    pub async fn sadd<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("SADD", key_value, value))
            .await
    }

    /// 异步从集合移除 MessagePack 成员，返回实际移除数量。
    pub async fn srem<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("SREM", key_value, value))
            .await
    }

    /// 异步判断集合是否包含给定 MessagePack 成员。
    pub async fn sismember<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<bool, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("SISMEMBER", key_value, value))
            .await
    }

    /// 异步读取集合全部 MessagePack 成员（不保证返回顺序）。
    pub async fn smembers<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Vec<T>, RedisError> {
        self.run_spec(SmembersSpec::new(key_value)).await
    }

    /// 异步发送 `PING` 探活命令并返回服务端响应。
    pub async fn ping(&self) -> Result<String, RedisError> {
        self.run_spec(PingSpec).await
    }
}
