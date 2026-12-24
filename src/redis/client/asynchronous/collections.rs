use std::time::Duration;

use serde::{Serialize, de::DeserializeOwned};

use super::super::super::{commands, error::RedisError};
use super::super::{backend::RedisClient, decode};

impl RedisClient {
    /// 异步以秒为单位设置 key 的 TTL。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::expire_async::<&str>;
    /// ```
    pub async fn expire_async<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        ttl: Duration,
    ) -> Result<bool, RedisError> {
        let key_value = commands::key(&key_value, &self.inner.config)?;
        let seconds = commands::duration_seconds(ttl)?;
        let command = commands::key_int_command("EXPIRE", key_value, seconds, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步以毫秒为单位设置 key 的 TTL。
    ///
    /// 这是无条件 `PEXPIRE`，不校验锁 token；不要直接用它续租由
    /// [`RedisClient::try_lock_async`] 获取的锁。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::pexpire_async::<&str>;
    /// ```
    pub async fn pexpire_async<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        ttl: Duration,
    ) -> Result<bool, RedisError> {
        let key_value = commands::key(&key_value, &self.inner.config)?;
        let millis = commands::duration_millis(ttl)?;
        let command = commands::key_int_command("PEXPIRE", key_value, millis, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步删除 key 的 TTL。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::persist_async::<&str>;
    /// ```
    pub async fn persist_async<K: AsRef<[u8]>>(&self, key_value: K) -> Result<bool, RedisError> {
        let command = commands::key_command("PERSIST", key_value, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步返回 Redis 原生 TTL 秒数。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::ttl_async::<&str>;
    /// ```
    pub async fn ttl_async<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        let command = commands::key_command("TTL", key_value, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步返回 Redis 原生 TTL 毫秒数。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::pttl_async::<&str>;
    /// ```
    pub async fn pttl_async<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        let command = commands::key_command("PTTL", key_value, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步将 key 作为 Redis 原生十进制整数加一。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::incr_async::<&str>;
    /// ```
    pub async fn incr_async<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.incr_by_async(key_value, 1).await
    }

    /// 异步将 key 作为 Redis 原生十进制整数增加指定值。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::incr_by_async::<&str>;
    /// ```
    pub async fn incr_by_async<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        amount: i64,
    ) -> Result<i64, RedisError> {
        let command = commands::key_int_command("INCRBY", key_value, amount, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步将 key 作为 Redis 原生十进制整数减一。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::decr_async::<&str>;
    /// ```
    pub async fn decr_async<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.decr_by_async(key_value, 1).await
    }

    /// 异步将 key 作为 Redis 原生十进制整数减少指定值。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::decr_by_async::<&str>;
    /// ```
    pub async fn decr_by_async<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        amount: i64,
    ) -> Result<i64, RedisError> {
        let command = commands::key_int_command("DECRBY", key_value, amount, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步从列表左侧压入一个 MessagePack 值。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::lpush_async::<&str, u8>;
    /// ```
    pub async fn lpush_async<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        let command =
            commands::key_encoded_command("LPUSH", key_value, &value, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步从列表右侧压入一个 MessagePack 值。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::rpush_async::<&str, u8>;
    /// ```
    pub async fn rpush_async<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        let command =
            commands::key_encoded_command("RPUSH", key_value, &value, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步从列表左侧弹出一个 MessagePack 值。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::lpop_async::<&str, u8>;
    /// ```
    pub async fn lpop_async<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Option<T>, RedisError> {
        let command = commands::key_command("LPOP", key_value, &self.inner.config)?;
        let value: Option<Vec<u8>> = self.execute_async(&command).await?;
        commands::decode_optional_value(value, &self.inner.config)
    }

    /// 异步从列表右侧弹出一个 MessagePack 值。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::rpop_async::<&str, u8>;
    /// ```
    pub async fn rpop_async<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Option<T>, RedisError> {
        let command = commands::key_command("RPOP", key_value, &self.inner.config)?;
        let value: Option<Vec<u8>> = self.execute_async(&command).await?;
        commands::decode_optional_value(value, &self.inner.config)
    }

    /// 异步读取列表范围。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::lrange_async::<&str, u8>;
    /// ```
    pub async fn lrange_async<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
        start: isize,
        stop: isize,
    ) -> Result<Vec<T>, RedisError> {
        let command = commands::lrange_command(key_value, start, stop, &self.inner.config)?;
        let values: Vec<Vec<u8>> = self.execute_async(&command).await?;
        decode::decode_collection(values, &self.inner.config)
    }

    /// 异步向集合加入一个 MessagePack 值。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::sadd_async::<&str, u8>;
    /// ```
    pub async fn sadd_async<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        let command = commands::key_encoded_command("SADD", key_value, &value, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步从集合移除一个 MessagePack 值。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::srem_async::<&str, u8>;
    /// ```
    pub async fn srem_async<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        let command = commands::key_encoded_command("SREM", key_value, &value, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步判断集合是否包含一个 MessagePack 值。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::sismember_async::<&str, u8>;
    /// ```
    pub async fn sismember_async<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<bool, RedisError> {
        let command =
            commands::key_encoded_command("SISMEMBER", key_value, &value, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步读取集合全部 MessagePack 成员。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::smembers_async::<&str, u8>;
    /// ```
    pub async fn smembers_async<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Vec<T>, RedisError> {
        let command = commands::key_command("SMEMBERS", key_value, &self.inner.config)?;
        let values: Vec<Vec<u8>> = self.execute_async(&command).await?;
        decode::decode_collection(values, &self.inner.config)
    }

    /// 异步向 Redis 发送 `PING`。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::ping_async;
    /// ```
    pub async fn ping_async(&self) -> Result<String, RedisError> {
        let command = ::redis::cmd("PING");
        self.execute_async(&command).await
    }
}
