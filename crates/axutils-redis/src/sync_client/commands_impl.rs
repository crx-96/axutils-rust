//! [`RedisClient`] 的字符串、租约锁、键批量与 Hash 同步命令实现。

use std::time::Duration;

use serde::{Serialize, de::DeserializeOwned};

use super::RedisClient;
use crate::{
    commands::{
        self, DeleteManySpec, HashEntries, HashFieldScalarSpec, HgetBytesSpec, HgetSpec,
        HgetallBytesSpec, HgetallSpec, HmgetBytesSpec, HmgetSpec, HsetBytesSpec, HsetManyBytesSpec,
        HsetManySpec, HsetSpec, KeyGetBytesSpec, KeyGetEncodedSpec, KeyScalarSpec, LockAcquireSpec,
        MgetBytesSpec, MgetSpec, MsetBytesSpec, MsetSpec, SetBytesNxSpec, SetBytesSpec,
        SetEncodedSpec, SetNxEncodedSpec,
    },
    error::RedisError,
    lock::{self, RedisLockGuard},
};

impl RedisClient {
    // =========================================================================
    // 字符串与租约锁（11 类命令）
    // =========================================================================

    /// 读取 MessagePack 值；key 不存在时返回 `None`。
    pub fn get<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(KeyGetEncodedSpec::new("GET", key_value))
    }

    /// 读取 raw 字节；key 不存在时返回 `None`。
    pub fn get_bytes<K: AsRef<[u8]>>(&self, key_value: K) -> Result<Option<Vec<u8>>, RedisError> {
        self.run_spec(KeyGetBytesSpec::new("GET", key_value))
    }

    /// 写入 MessagePack 值。
    pub fn set<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<(), RedisError> {
        self.run_spec(SetEncodedSpec::new(key_value, value, None, false))
    }

    /// 写入 raw 字节。
    pub fn set_bytes<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        value: V,
    ) -> Result<(), RedisError> {
        self.run_spec(SetBytesSpec::new(key_value, value, None))
    }

    /// 使用原子 `SET ... PX` 写入带毫秒 TTL 的 MessagePack 值。
    pub fn set_with_expiry<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        self.run_spec(SetEncodedSpec::new(key_value, value, Some(ttl), false))
    }

    /// 使用原子 `SET ... PX` 写入带毫秒 TTL 的 raw 字节。
    pub fn set_bytes_with_expiry<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        value: V,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        self.run_spec(SetBytesSpec::new(key_value, value, Some(ttl)))
    }

    /// 仅在 key 不存在时写入 MessagePack 值，返回是否写入成功。
    pub fn set_nx<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<bool, RedisError> {
        self.run_spec(SetNxEncodedSpec::new(key_value, value, None))
    }

    /// 仅在 key 不存在时以原子 `SET ... PX NX` 写入带 TTL 的 MessagePack 值。
    pub fn set_nx_with_expiry<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
        ttl: Duration,
    ) -> Result<bool, RedisError> {
        self.run_spec(SetNxEncodedSpec::new(key_value, value, Some(ttl)))
    }

    /// 仅在 key 不存在时写入 raw 字节，返回是否写入成功。
    pub fn set_bytes_nx<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        value: V,
    ) -> Result<bool, RedisError> {
        self.run_spec(SetBytesNxSpec::new(key_value, value, None))
    }

    /// 仅在 key 不存在时以原子 `SET ... PX NX` 写入带 TTL 的 raw 字节。
    pub fn set_bytes_nx_with_expiry<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        value: V,
        ttl: Duration,
    ) -> Result<bool, RedisError> {
        self.run_spec(SetBytesNxSpec::new(key_value, value, Some(ttl)))
    }

    /// 尝试获取带 32 字节 CSPRNG token 与 TTL 的单键租约锁；抢锁失败返回 `Ok(None)`。
    pub fn try_lock<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        ttl: Duration,
    ) -> Result<Option<RedisLockGuard>, RedisError> {
        let key_bytes = commands::validate_key(&key_value, &self.inner.limits)?;
        let (ttl_millis, effective_ttl) = lock::lock_ttl(ttl)?;
        let token = lock::generate_token()?;
        let acquired = self.run_spec(LockAcquireSpec::new(key_bytes, &token, ttl_millis))?;
        if acquired {
            Ok(Some(RedisLockGuard::new(
                self.clone(),
                key_bytes.to_vec(),
                token,
                effective_ttl,
            )))
        } else {
            Ok(None)
        }
    }

    // =========================================================================
    // 键与批量操作（7 类命令）
    // =========================================================================

    /// 删除单个 key 并返回实际删除数量。
    pub fn delete<K: AsRef<[u8]>>(&self, key_value: K) -> Result<u64, RedisError> {
        self.run_spec(KeyScalarSpec::new("DEL", key_value))
    }

    /// 有界批量删除 key，Cluster 模式发送前校验全部 key 同槽。
    pub fn delete_many<I, K>(&self, keys: I) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = K>,
        K: AsRef<[u8]>,
    {
        self.run_spec(DeleteManySpec::new(keys))
    }

    /// 判断 key 是否存在。
    pub fn exists<K: AsRef<[u8]>>(&self, key_value: K) -> Result<bool, RedisError> {
        self.run_spec(KeyScalarSpec::new("EXISTS", key_value))
    }

    /// 按输入顺序批量读取 MessagePack 值，Cluster 模式发送前校验同槽。
    pub fn mget<I, K, T>(&self, keys: I) -> Result<Vec<Option<T>>, RedisError>
    where
        I: IntoIterator<Item = K>,
        K: AsRef<[u8]>,
        T: DeserializeOwned,
    {
        self.run_spec(MgetSpec::new(keys))
    }

    /// 按输入顺序批量读取 raw 字节，Cluster 模式发送前校验同槽。
    pub fn mget_bytes<I, K>(&self, keys: I) -> Result<Vec<Option<Vec<u8>>>, RedisError>
    where
        I: IntoIterator<Item = K>,
        K: AsRef<[u8]>,
    {
        self.run_spec(MgetBytesSpec::new(keys))
    }

    /// 有界批量写入 MessagePack 值，Cluster 模式发送前校验同槽。
    pub fn mset<I, K, T>(&self, entries: I) -> Result<(), RedisError>
    where
        I: IntoIterator<Item = (K, T)>,
        K: AsRef<[u8]>,
        T: Serialize,
    {
        self.run_spec(MsetSpec::new(entries))
    }

    /// 有界批量写入 raw 字节，Cluster 模式发送前校验同槽。
    pub fn mset_bytes<I, K, V>(&self, entries: I) -> Result<(), RedisError>
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<[u8]>,
        V: AsRef<[u8]>,
    {
        self.run_spec(MsetBytesSpec::new(entries))
    }

    // =========================================================================
    // Hash 操作（13 类命令）
    // =========================================================================

    /// 读取 Hash 中的 MessagePack 值；field 不存在时返回 `None`。
    pub fn hget<K: AsRef<[u8]>, F: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(HgetSpec::new(key_value, field_value))
    }

    /// 读取 Hash 中的 raw 字节；field 不存在时返回 `None`。
    pub fn hget_bytes<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<Option<Vec<u8>>, RedisError> {
        self.run_spec(HgetBytesSpec::new(key_value, field_value))
    }

    /// 写入单个 MessagePack Hash field，返回新增 field 数量。
    pub fn hset<K: AsRef<[u8]>, F: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        field_value: F,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(HsetSpec::new(key_value, field_value, value))
    }

    /// 写入单个 raw Hash field，返回新增 field 数量。
    pub fn hset_bytes<K: AsRef<[u8]>, F: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
        value: V,
    ) -> Result<u64, RedisError> {
        self.run_spec(HsetBytesSpec::new(key_value, field_value, value))
    }

    /// 读取 Hash 全部 field 与 MessagePack 值，保留 Redis 返回顺序。
    pub fn hgetall<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Vec<(Vec<u8>, T)>, RedisError> {
        self.run_spec(HgetallSpec::new(key_value))
    }

    /// 读取 Hash 全部 field 与 raw 值，保留 Redis 返回顺序。
    pub fn hgetall_bytes<K: AsRef<[u8]>>(&self, key_value: K) -> Result<HashEntries, RedisError> {
        self.run_spec(HgetallBytesSpec::new(key_value))
    }

    /// 删除单个 Hash field 并返回实际删除数量。
    pub fn hdel<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<u64, RedisError> {
        self.run_spec(HashFieldScalarSpec::new("HDEL", key_value, field_value))
    }

    /// 判断 Hash field 是否存在。
    pub fn hexists<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<bool, RedisError> {
        self.run_spec(HashFieldScalarSpec::new("HEXISTS", key_value, field_value))
    }

    /// 返回 Hash 的 field 数量。
    pub fn hlen<K: AsRef<[u8]>>(&self, key_value: K) -> Result<u64, RedisError> {
        self.run_spec(KeyScalarSpec::new("HLEN", key_value))
    }

    /// 有界批量写入 MessagePack Hash field，返回新增 field 数量。
    pub fn hset_many<I, K, F, T>(&self, key_value: K, entries: I) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = (F, T)>,
        K: AsRef<[u8]>,
        F: AsRef<[u8]>,
        T: Serialize,
    {
        self.run_spec(HsetManySpec::new(key_value, entries))
    }

    /// 有界批量写入 raw Hash field，返回新增 field 数量。
    pub fn hset_many_bytes<I, K, F, V>(&self, key_value: K, entries: I) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = (F, V)>,
        K: AsRef<[u8]>,
        F: AsRef<[u8]>,
        V: AsRef<[u8]>,
    {
        self.run_spec(HsetManyBytesSpec::new(key_value, entries))
    }

    /// 有界批量读取 Hash 指定字段并反序列化为 MessagePack 目标类型，顺序与入参一致。
    ///
    /// 空字段集合先校验 `key` 后直接短路返回空 `Vec`；输入字段数与字节数受 `max_batch_items`、
    /// `max_batch_bytes` 约束，响应单值与总字节受 `max_value_bytes`、`max_response_bytes` 约束。
    pub fn hmget<I, K, F, T>(&self, key_value: K, fields: I) -> Result<Vec<Option<T>>, RedisError>
    where
        I: IntoIterator<Item = F>,
        K: AsRef<[u8]>,
        F: AsRef<[u8]>,
        T: DeserializeOwned,
    {
        self.run_spec(HmgetSpec::new(key_value, fields))
    }

    /// 有界批量读取 Hash 指定字段的原始字节，顺序与入参一致。
    pub fn hmget_bytes<I, K, F>(
        &self,
        key_value: K,
        fields: I,
    ) -> Result<Vec<Option<Vec<u8>>>, RedisError>
    where
        I: IntoIterator<Item = F>,
        K: AsRef<[u8]>,
        F: AsRef<[u8]>,
    {
        self.run_spec(HmgetBytesSpec::new(key_value, fields))
    }
}
