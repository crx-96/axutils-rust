use serde::{Serialize, de::DeserializeOwned};

use super::super::super::{codec, commands, error::RedisError};
use super::super::{backend::RedisClient, decode, input};

impl RedisClient {
    /// 异步读取 Hash 中的 MessagePack 值。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hget_async::<&str, &str, u8>;
    /// ```
    pub async fn hget_async<K: AsRef<[u8]>, F: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<Option<T>, RedisError> {
        let command =
            commands::hash_field_command("HGET", key_value, field_value, &self.inner.config)?;
        let value: Option<Vec<u8>> = self.execute_async(&command).await?;
        commands::decode_optional_value(value, &self.inner.config)
    }

    /// 异步读取 Hash 中的 raw 字节。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hget_bytes_async::<&str, &str>;
    /// ```
    pub async fn hget_bytes_async<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<Option<Vec<u8>>, RedisError> {
        let command =
            commands::hash_field_command("HGET", key_value, field_value, &self.inner.config)?;
        let value: Option<Vec<u8>> = self.execute_async(&command).await?;
        commands::check_optional_value(value, &self.inner.config)
    }

    /// 异步写入一个 MessagePack Hash field。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hset_async::<&str, &str, u8>;
    /// ```
    pub async fn hset_async<K: AsRef<[u8]>, F: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        field_value: F,
        value: T,
    ) -> Result<u64, RedisError> {
        let command =
            commands::hash_set_encoded_command(key_value, field_value, &value, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步写入一个 raw Hash field。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hset_bytes_async::<&str, &str, Vec<u8>>;
    /// ```
    pub async fn hset_bytes_async<K: AsRef<[u8]>, F: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
        value: V,
    ) -> Result<u64, RedisError> {
        let command =
            commands::hash_set_raw_command(key_value, field_value, value, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步读取 Hash 全部 MessagePack field/value。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hgetall_async::<&str, u8>;
    /// ```
    pub async fn hgetall_async<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Vec<(Vec<u8>, T)>, RedisError> {
        // hgetall_bytes_async 已完成协议形状及单值/总量预算检查，这里直接反序列化。
        let entries = self.hgetall_bytes_async(key_value).await?;
        entries
            .into_iter()
            .map(|(field_value, bytes)| {
                codec::decode_unchecked(&bytes).map(|value| (field_value, value))
            })
            .collect()
    }

    /// 异步读取 Hash 全部 raw field/value。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hgetall_bytes_async::<&str>;
    /// ```
    pub async fn hgetall_bytes_async<K: AsRef<[u8]>>(
        &self,
        key_value: K,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, RedisError> {
        let command = commands::key_command("HGETALL", key_value, &self.inner.config)?;
        // 在执行层严格解码协议回复，再对整批二进制数据应用本地预算。
        let decode::HashReply(entries) = self.execute_async(&command).await?;
        decode::check_hash_entries(entries, &self.inner.config)
    }

    /// 异步删除一个 Hash field。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hdel_async::<&str, &str>;
    /// ```
    pub async fn hdel_async<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<u64, RedisError> {
        let command =
            commands::hash_field_command("HDEL", key_value, field_value, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步判断 Hash field 是否存在。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hexists_async::<&str, &str>;
    /// ```
    pub async fn hexists_async<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<bool, RedisError> {
        let command =
            commands::hash_field_command("HEXISTS", key_value, field_value, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步返回 Hash field 数量。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hlen_async::<&str>;
    /// ```
    pub async fn hlen_async<K: AsRef<[u8]>>(&self, key_value: K) -> Result<u64, RedisError> {
        let command = commands::key_command("HLEN", key_value, &self.inner.config)?;
        self.execute_async(&command).await
    }

    /// 异步有界批量写入 MessagePack Hash field。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hset_many_async::<[(&str, u8); 1], &str, &str, u8>;
    /// ```
    pub async fn hset_many_async<I, K, F, T>(
        &self,
        key_value: K,
        entries: I,
    ) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = (F, T)>,
        K: AsRef<[u8]>,
        F: AsRef<[u8]>,
        T: Serialize,
    {
        let Some(command) = input::build_hset_command(key_value, entries, &self.inner.config)?
        else {
            return Ok(0);
        };
        self.execute_async(&command).await
    }

    /// 异步有界批量写入 raw Hash field。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::hset_many_bytes_async::<[(&str, Vec<u8>); 1], &str, &str, Vec<u8>>;
    /// ```
    pub async fn hset_many_bytes_async<I, K, F, V>(
        &self,
        key_value: K,
        entries: I,
    ) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = (F, V)>,
        K: AsRef<[u8]>,
        F: AsRef<[u8]>,
        V: AsRef<[u8]>,
    {
        let Some(command) =
            input::build_hset_bytes_command(key_value, entries, &self.inner.config)?
        else {
            return Ok(0);
        };
        self.execute_async(&command).await
    }
}
