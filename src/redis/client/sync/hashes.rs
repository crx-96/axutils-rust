use serde::{Serialize, de::DeserializeOwned};

use super::super::super::{codec, commands, error::RedisError};
use super::super::{backend::RedisClient, decode, input};

impl RedisClient {
    /// 读取 Hash 中的 MessagePack 值；field 不存在时返回 `None`。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hget::<&str, &str, u8>;
    /// ```
    pub fn hget<K: AsRef<[u8]>, F: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<Option<T>, RedisError> {
        let command =
            commands::hash_field_command("HGET", key_value, field_value, &self.inner.config)?;
        let value: Option<Vec<u8>> = self.execute_sync(&command)?;
        commands::decode_optional_value(value, &self.inner.config)
    }

    /// 读取 Hash 中的 raw 字节；field 不存在时返回 `None`。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hget_bytes::<&str, &str>;
    /// ```
    pub fn hget_bytes<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<Option<Vec<u8>>, RedisError> {
        let command =
            commands::hash_field_command("HGET", key_value, field_value, &self.inner.config)?;
        let value: Option<Vec<u8>> = self.execute_sync(&command)?;
        commands::check_optional_value(value, &self.inner.config)
    }

    /// 写入一个 MessagePack Hash field，并返回新增 field 数量。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hset::<&str, &str, u8>;
    /// ```
    pub fn hset<K: AsRef<[u8]>, F: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        field_value: F,
        value: T,
    ) -> Result<u64, RedisError> {
        let command =
            commands::hash_set_encoded_command(key_value, field_value, &value, &self.inner.config)?;
        self.execute_sync(&command)
    }

    /// 写入一个 raw Hash field，并返回新增 field 数量。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hset_bytes::<&str, &str, Vec<u8>>;
    /// ```
    pub fn hset_bytes<K: AsRef<[u8]>, F: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
        value: V,
    ) -> Result<u64, RedisError> {
        let command =
            commands::hash_set_raw_command(key_value, field_value, value, &self.inner.config)?;
        self.execute_sync(&command)
    }

    /// 读取 Hash 全部 field 和 MessagePack 值，保留 Redis 返回顺序。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hgetall::<&str, u8>;
    /// ```
    pub fn hgetall<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Vec<(Vec<u8>, T)>, RedisError> {
        // 先复用 raw 响应的结构和单值/总量预算检查，再直接反序列化，不返回部分成功结果。
        let entries = self.hgetall_bytes(key_value)?;
        entries
            .into_iter()
            .map(|(field_value, bytes)| {
                codec::decode_unchecked(&bytes).map(|value| (field_value, value))
            })
            .collect()
    }

    /// 读取 Hash 全部 field 和 raw 值，保留 Redis 返回顺序。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hgetall_bytes::<&str>;
    /// ```
    #[allow(clippy::type_complexity)]
    pub fn hgetall_bytes<K: AsRef<[u8]>>(
        &self,
        key_value: K,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, RedisError> {
        let command = commands::key_command("HGETALL", key_value, &self.inner.config)?;
        // 在执行层严格解码协议回复，再对整批二进制数据应用本地预算。
        let decode::HashReply(entries) = self.execute_sync(&command)?;
        decode::check_hash_entries(entries, &self.inner.config)
    }

    /// 删除一个 Hash field，并返回实际删除数量。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hdel::<&str, &str>;
    /// ```
    pub fn hdel<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<u64, RedisError> {
        let command =
            commands::hash_field_command("HDEL", key_value, field_value, &self.inner.config)?;
        self.execute_sync(&command)
    }

    /// 判断 Hash field 是否存在。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hexists::<&str, &str>;
    /// ```
    pub fn hexists<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<bool, RedisError> {
        let command =
            commands::hash_field_command("HEXISTS", key_value, field_value, &self.inner.config)?;
        self.execute_sync(&command)
    }

    /// 返回 Hash field 数量。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hlen::<&str>;
    /// ```
    pub fn hlen<K: AsRef<[u8]>>(&self, key_value: K) -> Result<u64, RedisError> {
        let command = commands::key_command("HLEN", key_value, &self.inner.config)?;
        self.execute_sync(&command)
    }

    /// 有界批量写入 MessagePack Hash field，并返回新增 field 数量。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hset_many::<[(&str, u8); 1], &str, &str, u8>;
    /// ```
    pub fn hset_many<I, K, F, T>(&self, key_value: K, entries: I) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = (F, T)>,
        K: AsRef<[u8]>,
        F: AsRef<[u8]>,
        T: Serialize,
    {
        // 共享构建器按数量和字节约束直接装配 HSET，空 entries 返回 None 保持本地空操作。
        let Some(command) = input::build_hset_command(key_value, entries, &self.inner.config)?
        else {
            return Ok(0);
        };
        self.execute_sync(&command)
    }

    /// 有界批量写入 raw Hash field，并返回新增 field 数量。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hset_many_bytes::<[(&str, Vec<u8>); 1], &str, &str, Vec<u8>>;
    /// ```
    pub fn hset_many_bytes<I, K, F, V>(&self, key_value: K, entries: I) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = (F, V)>,
        K: AsRef<[u8]>,
        F: AsRef<[u8]>,
        V: AsRef<[u8]>,
    {
        // 共享构建器按数量和字节约束直接装配 HSET，空 entries 返回 None 保持本地空操作。
        let Some(command) =
            input::build_hset_bytes_command(key_value, entries, &self.inner.config)?
        else {
            return Ok(0);
        };
        self.execute_sync(&command)
    }
}
