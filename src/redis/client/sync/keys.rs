use serde::{Serialize, de::DeserializeOwned};

use super::super::super::{codec, commands, error::RedisError};
use super::super::{backend::RedisClient, decode, input};

impl RedisClient {
    /// 删除一个 key 并返回实际删除数量。
    ///
    /// 这是无条件 `DEL`，不校验锁 token；不要直接用它释放由
    /// [`RedisClient::try_lock`] 获取的锁。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::delete::<&str>;
    /// ```
    pub fn delete<K: AsRef<[u8]>>(&self, key_value: K) -> Result<u64, RedisError> {
        // 在取得连接前校验 key 借用切片；后续参数校验失败也不会发送命令。
        let key_value = commands::key(&key_value, &self.inner.config)?;
        // 按 Redis 参数顺序装配已校验输入，二进制内容不经字符串拼接。
        let command = commands::command("DEL", [key_value]);
        self.execute_sync(&command)
    }

    /// 有界批量删除 key，并返回实际删除数量。
    ///
    /// Cluster 模式会在输入预算检查后、发送前拒绝不同 slot 的 key，返回 `CrossSlot`。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::delete_many::<[&str; 1], &str>;
    /// ```
    pub fn delete_many<I, K>(&self, keys: I) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = K>,
        K: AsRef<[u8]>,
    {
        // 直接构建有界命令并检查 Cluster slot，空输入返回 None 以保持本地空操作。
        let Some(command) = input::build_keys_command("DEL", keys, &self.inner.config)? else {
            return Ok(0);
        };
        self.execute_sync(&command)
    }

    /// 判断 key 是否存在。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::exists::<&str>;
    /// ```
    pub fn exists<K: AsRef<[u8]>>(&self, key_value: K) -> Result<bool, RedisError> {
        // 在取得连接前校验 key 借用切片；后续参数校验失败也不会发送命令。
        let key_value = commands::key(&key_value, &self.inner.config)?;
        // 按 Redis 参数顺序装配已校验输入，二进制内容不经字符串拼接。
        let command = commands::command("EXISTS", [key_value]);
        self.execute_sync(&command)
    }

    /// 按输入顺序批量读取 MessagePack 值。
    ///
    /// Cluster 模式会在输入预算检查后、发送前拒绝不同 slot 的 key，返回 `CrossSlot`。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::mget::<[&str; 1], &str, u8>;
    /// ```
    pub fn mget<I, K, T>(&self, keys: I) -> Result<Vec<Option<T>>, RedisError>
    where
        I: IntoIterator<Item = K>,
        K: AsRef<[u8]>,
        T: DeserializeOwned,
    {
        // 直接构建有界命令并检查 Cluster slot，空输入返回 None 以保持本地空操作。
        let Some(command) = input::build_keys_command("MGET", keys, &self.inner.config)? else {
            return Ok(Vec::new());
        };
        let values: Vec<Option<Vec<u8>>> = self.execute_sync(&command)?;
        // 同步 typed MGET 按项检查并立即解码，保留此前解码错误优先于后续预算错误的顺序；
        // add_response_bytes 已验证单值上限，这里直接反序列化。
        let mut response_bytes = 0;
        values
            .into_iter()
            .map(|value| {
                value
                    .map(|bytes| {
                        response_bytes = commands::add_response_bytes(
                            response_bytes,
                            &bytes,
                            &self.inner.config,
                        )?;
                        codec::decode_unchecked(&bytes)
                    })
                    .transpose()
            })
            .collect()
    }

    /// 按输入顺序批量读取 raw 字节。
    ///
    /// Cluster 模式会在输入预算检查后、发送前拒绝不同 slot 的 key，返回 `CrossSlot`。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::mget_bytes::<[&str; 1], &str>;
    /// ```
    pub fn mget_bytes<I, K>(&self, keys: I) -> Result<Vec<Option<Vec<u8>>>, RedisError>
    where
        I: IntoIterator<Item = K>,
        K: AsRef<[u8]>,
    {
        // 直接构建有界命令并检查 Cluster slot，空输入返回 None 以保持本地空操作。
        let Some(command) = input::build_keys_command("MGET", keys, &self.inner.config)? else {
            return Ok(Vec::new());
        };
        let values: Vec<Option<Vec<u8>>> = self.execute_sync(&command)?;
        decode::check_optional_values(values, &self.inner.config)
    }

    /// 有界批量写入 MessagePack 值。
    ///
    /// Cluster 模式会在输入预算检查后、发送前拒绝不同 slot 的 key，返回 `CrossSlot`。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::mset::<[(&str, u8); 1], &str, u8>;
    /// ```
    pub fn mset<I, K, T>(&self, entries: I) -> Result<(), RedisError>
    where
        I: IntoIterator<Item = (K, T)>,
        K: AsRef<[u8]>,
        T: Serialize,
    {
        // 共享构建器按数量、字节和适用的 slot 约束完整校验，空批次返回 None。
        let Some(command) = input::build_mset_command(entries, &self.inner.config)? else {
            return Ok(());
        };
        self.execute_sync::<()>(&command)
    }

    /// 有界批量写入 raw 字节。
    ///
    /// Cluster 模式会在输入预算检查后、发送前拒绝不同 slot 的 key，返回 `CrossSlot`。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::RedisClient;
    ///
    /// let _ = RedisClient::mset_bytes::<[(&str, Vec<u8>); 1], &str, Vec<u8>>;
    /// ```
    pub fn mset_bytes<I, K, V>(&self, entries: I) -> Result<(), RedisError>
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<[u8]>,
        V: AsRef<[u8]>,
    {
        // 共享构建器按数量、字节和适用的 slot 约束完整校验，空批次返回 None。
        let Some(command) = input::build_mset_bytes_command(entries, &self.inner.config)? else {
            return Ok(());
        };
        self.execute_sync::<()>(&command)
    }
}
