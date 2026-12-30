//! 同步与异步客户端共用的 [`CommandSpec`] 命令规格层。
//!
//! 将 48 类 Redis 命令的本地输入校验、Cluster 同槽（hash slot）检查、RESP 装配、
//! 响应字节/集合数量预算校验与 MessagePack 反序列化全部沉淀为单一实现，
//! 由 `RedisClient` 与 `AsyncRedisClient` 通过 `run_spec` 共享执行。

use std::{marker::PhantomData, time::Duration};

#[cfg(feature = "cluster")]
use redis::cluster_routing::Slot;
use redis::{Arg, Cmd, FromRedisValue, ParsingError, Value, cmd as redis_cmd};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    codec::{self, LimitedWriter},
    config::RedisLimits,
    error::RedisError,
    transaction::{duration_millis, duration_seconds},
};

/// 命令规格校验与装配后的执行计划。
pub(crate) enum PreparedCommand<O> {
    /// 合法的本地空操作（例如空批量输入），直接返回结果而不建连。
    ShortCircuit(O),
    /// 已通过全部本地预算与同槽校验、待发送到后端的 RESP 命令。
    Send(Cmd),
}

/// 同步与异步 Redis 客户端共用的统一命令规格契约。
pub(crate) trait CommandSpec {
    /// 上游驱动从网络响应直接解析出的线协议类型。
    type Wire: FromRedisValue;
    /// 应用本地响应预算与业务解码后返回给调用方的最终类型。
    type Output;

    /// 校验全部输入预算与 Cluster 哈希槽，并装配 RESP 命令或返回短路结果。
    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError>;

    /// 对上游协议回复应用单值/累计字节/集合项数预算并完成最终解码。
    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError>;
}

/// 原始二进制 Hash 键值对列表（保留 Redis 返回顺序，不排序、不合并同名 field）。
pub(crate) type HashEntries = Vec<(Vec<u8>, Vec<u8>)>;

/// `HGETALL` 的线协议回复包装：在驱动层验证回复形状，避免协议错误被误判为本地预算错误。
pub(crate) struct HashReply(pub(crate) HashEntries);

impl FromRedisValue for HashReply {
    /// 仅接受 RESP2 偶数长度数组与 RESP3 Map，严格要求 field/value 均为 BulkString。
    fn from_redis_value(reply: Value) -> Result<Self, ParsingError> {
        let entries = match without_attributes(reply) {
            Value::Map(pairs) => pairs.into_iter().map(hash_pair).collect::<Result<_, _>>()?,
            Value::Array(items) if items.len().is_multiple_of(2) => {
                let mut items = items.into_iter();
                let mut entries = Vec::with_capacity(items.len() / 2);
                while let (Some(field), Some(value)) = (items.next(), items.next()) {
                    entries.push(hash_pair((field, value))?);
                }
                entries
            }
            _ => return Err(ParsingError::from("invalid HGETALL reply shape")),
        };
        Ok(Self(entries))
    }
}

/// 剥离 RESP3 外层属性元数据包装。
fn without_attributes(mut reply: Value) -> Value {
    while let Value::Attribute { data, .. } = reply {
        reply = *data;
    }
    reply
}

/// 提取原始二进制 field/value 对，拒绝将整数或 null 隐式转为字节。
fn hash_pair((field, value): (Value, Value)) -> Result<(Vec<u8>, Vec<u8>), ParsingError> {
    match (without_attributes(field), without_attributes(value)) {
        (Value::BulkString(field), Value::BulkString(value)) => Ok((field, value)),
        _ => Err(ParsingError::from("expected HGETALL bulk strings")),
    }
}

/// 校验非空 key 并返回原借用切片。
pub(crate) fn validate_key<'a, K: AsRef<[u8]> + ?Sized>(
    value: &'a K,
    limits: &RedisLimits,
) -> Result<&'a [u8], RedisError> {
    let slice = value.as_ref();
    if slice.is_empty() || slice.len() > limits.max_key_bytes {
        return Err(RedisError::InvalidKey);
    }
    Ok(slice)
}

/// 校验非空 Hash field 并返回原借用切片。
fn validate_field<'a, F: AsRef<[u8]> + ?Sized>(
    value: &'a F,
    limits: &RedisLimits,
) -> Result<&'a [u8], RedisError> {
    let slice = value.as_ref();
    if slice.is_empty() || slice.len() > limits.max_key_bytes {
        return Err(RedisError::InvalidField);
    }
    Ok(slice)
}

/// 在 Cluster 模式下验证多 key 命令的所有 key 落在同一个 hash slot。
pub(crate) fn check_key_slots<'a>(
    keys: impl IntoIterator<Item = &'a [u8]>,
    limits: &RedisLimits,
) -> Result<(), RedisError> {
    #[cfg(feature = "cluster")]
    if limits.is_cluster {
        let mut slots = keys.into_iter().map(Slot::for_key);
        if slots
            .next()
            .is_some_and(|first| slots.any(|slot| slot != first))
        {
            return Err(RedisError::CrossSlot);
        }
    }
    #[cfg(not(feature = "cluster"))]
    let _ = (keys, limits);
    Ok(())
}

/// 按固定步长提取已装配命令中的 key 字节切片，供 Cluster 跨槽校验复用。
fn command_key_args(command: &Cmd, step: usize) -> impl Iterator<Item = &[u8]> {
    command
        .args_iter()
        .skip(1)
        .step_by(step)
        .filter_map(|arg| match arg {
            Arg::Simple(bytes) => Some(bytes),
            _ => None,
        })
}

/// 带溢出保护的批量输入字节累加。
pub(crate) fn add_batch_bytes(
    current: usize,
    additional: usize,
    limits: &RedisLimits,
) -> Result<usize, RedisError> {
    let total = current
        .checked_add(additional)
        .ok_or(RedisError::ValueTooLarge {
            limit: limits.max_batch_bytes,
        })?;
    if total > limits.max_batch_bytes {
        return Err(RedisError::ValueTooLarge {
            limit: limits.max_batch_bytes,
        });
    }
    Ok(total)
}

/// 检查单值响应字节上限。
fn check_value_response(bytes: &[u8], limits: &RedisLimits) -> Result<(), RedisError> {
    if bytes.len() > limits.max_value_bytes {
        Err(RedisError::ValueTooLarge {
            limit: limits.max_value_bytes,
        })
    } else {
        Ok(())
    }
}

/// 累加多项响应字节（优先保持单值超限错误）。
pub(crate) fn add_response_bytes(
    current: usize,
    bytes: &[u8],
    limits: &RedisLimits,
) -> Result<usize, RedisError> {
    check_value_response(bytes, limits)?;
    add_response_part(current, bytes.len(), limits)
}

/// 仅累加字节长度至总响应预算（供已通过 key 预算校验的 Hash field 使用）。
fn add_response_part(
    current: usize,
    bytes: usize,
    limits: &RedisLimits,
) -> Result<usize, RedisError> {
    let total = current
        .checked_add(bytes)
        .ok_or(RedisError::ResponseTooLarge {
            limit: limits.max_response_bytes,
        })?;
    if total > limits.max_response_bytes {
        return Err(RedisError::ResponseTooLarge {
            limit: limits.max_response_bytes,
        });
    }
    Ok(total)
}

/// 检查所有存在值的单值与累计响应字节预算并原样返回。
fn check_optional_values(
    values: Vec<Option<Vec<u8>>>,
    limits: &RedisLimits,
) -> Result<Vec<Option<Vec<u8>>>, RedisError> {
    let mut response_bytes = 0;
    for bytes in values.iter().flatten() {
        response_bytes = add_response_bytes(response_bytes, bytes, limits)?;
    }
    Ok(values)
}

/// 检查 HGETALL 返回的项数、field 合法性与累计响应字节预算。
fn check_hash_entries(
    entries: HashEntries,
    limits: &RedisLimits,
) -> Result<HashEntries, RedisError> {
    if entries.len() > limits.max_collection_items {
        return Err(RedisError::CollectionTooLarge {
            limit: limits.max_collection_items,
        });
    }
    let mut response_bytes = 0;
    for (field, value) in &entries {
        if field.is_empty() || field.len() > limits.max_key_bytes {
            return Err(RedisError::InvalidField);
        }
        response_bytes = add_response_part(response_bytes, field.len(), limits)?;
        response_bytes = add_response_bytes(response_bytes, value, limits)?;
    }
    Ok(entries)
}

/// 检查集合/列表返回项数、单值与总响应字节后逐项解码 MessagePack。
fn decode_collection<T: DeserializeOwned>(
    values: Vec<Vec<u8>>,
    limits: &RedisLimits,
) -> Result<Vec<T>, RedisError> {
    if values.len() > limits.max_collection_items {
        return Err(RedisError::CollectionTooLarge {
            limit: limits.max_collection_items,
        });
    }
    let mut response_bytes = 0;
    values
        .into_iter()
        .map(|bytes| {
            response_bytes = add_response_bytes(response_bytes, &bytes, limits)?;
            codec::decode_unchecked(&bytes)
        })
        .collect()
}

/// 构造多 key 命令（`DEL` / `MGET`）；空输入返回 `Ok(None)`，发送前校验 Cluster 同槽。
fn build_keys_command<I, K>(
    name: &'static str,
    keys: I,
    limits: &RedisLimits,
) -> Result<Option<Cmd>, RedisError>
where
    I: IntoIterator<Item = K>,
    K: AsRef<[u8]>,
{
    let mut command: Option<Cmd> = None;
    let mut total = 0usize;
    for (count, key_value) in keys.into_iter().enumerate() {
        if count >= limits.max_batch_items {
            return Err(RedisError::ValueTooLarge {
                limit: limits.max_batch_items,
            });
        }
        let key_value = validate_key(&key_value, limits)?;
        total = add_batch_bytes(total, key_value.len(), limits)?;
        command
            .get_or_insert_with(|| redis_cmd(name))
            .arg(key_value);
    }
    let Some(command) = command else {
        return Ok(None);
    };
    check_key_slots(command_key_args(&command, 1), limits)?;
    Ok(Some(command))
}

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

/// 单 key 加单个 MessagePack 值标量返回命令规格（`LPUSH`、`RPUSH`、`SADD`、`SREM`、`SISMEMBER`）。
pub(crate) struct KeyEncodedScalarSpec<K, T, O> {
    /// Redis 命令名。
    name: &'static str,
    /// 目标键。
    key: K,
    /// 待编码值。
    value: T,
    /// 标量输出类型标记。
    _marker: PhantomData<fn() -> O>,
}

impl<K, T, O> KeyEncodedScalarSpec<K, T, O> {
    /// 构造单 key MessagePack 标量返回规格。
    pub(crate) const fn new(name: &'static str, key: K, value: T) -> Self {
        Self {
            name,
            key,
            value,
            _marker: PhantomData,
        }
    }
}

impl<K: AsRef<[u8]>, T: Serialize, O: FromRedisValue> CommandSpec
    for KeyEncodedScalarSpec<K, T, O>
{
    type Wire = O;
    type Output = O;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let encoded = codec::encode(&self.value, limits.max_value_bytes)?;
        let mut cmd = redis_cmd(self.name);
        cmd.arg(key).arg(encoded.as_slice());
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}

/// 多 key 批量删除命令规格（`DEL k1 k2 ...`）。
pub(crate) struct DeleteManySpec<I, K> {
    /// 待删除键迭代器。
    keys: I,
    /// 键元素类型标记。
    _marker: PhantomData<fn() -> K>,
}

impl<I, K> DeleteManySpec<I, K> {
    /// 构造批量删除规格。
    pub(crate) const fn new(keys: I) -> Self {
        Self {
            keys,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = K>, K: AsRef<[u8]>> CommandSpec for DeleteManySpec<I, K> {
    type Wire = u64;
    type Output = u64;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        match build_keys_command("DEL", self.keys, limits)? {
            Some(cmd) => Ok(PreparedCommand::Send(cmd)),
            None => Ok(PreparedCommand::ShortCircuit(0)),
        }
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}

/// 批量读取 MessagePack 值命令规格（`MGET`）。
pub(crate) struct MgetSpec<I, K, T> {
    /// 键迭代器。
    keys: I,
    /// 键与目标值类型标记。
    _marker: PhantomData<fn() -> (K, T)>,
}

impl<I, K, T> MgetSpec<I, K, T> {
    /// 构造 MessagePack `MGET` 规格。
    pub(crate) const fn new(keys: I) -> Self {
        Self {
            keys,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = K>, K: AsRef<[u8]>, T: DeserializeOwned> CommandSpec
    for MgetSpec<I, K, T>
{
    type Wire = Vec<Option<Vec<u8>>>;
    type Output = Vec<Option<T>>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        match build_keys_command("MGET", self.keys, limits)? {
            Some(cmd) => Ok(PreparedCommand::Send(cmd)),
            None => Ok(PreparedCommand::ShortCircuit(Vec::new())),
        }
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        // 先校验全量单值与累计响应字节预算，再逐项反序列化，确保同步与异步错误优先级一致。
        check_optional_values(wire, limits)?
            .into_iter()
            .map(|value| {
                value
                    .map(|bytes| codec::decode_unchecked(&bytes))
                    .transpose()
            })
            .collect()
    }
}

/// 批量读取 raw 字节命令规格（`MGET` bytes）。
pub(crate) struct MgetBytesSpec<I, K> {
    /// 键迭代器。
    keys: I,
    /// 键类型标记。
    _marker: PhantomData<fn() -> K>,
}

impl<I, K> MgetBytesSpec<I, K> {
    /// 构造 raw 字节 `MGET` 规格。
    pub(crate) const fn new(keys: I) -> Self {
        Self {
            keys,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = K>, K: AsRef<[u8]>> CommandSpec for MgetBytesSpec<I, K> {
    type Wire = Vec<Option<Vec<u8>>>;
    type Output = Vec<Option<Vec<u8>>>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        match build_keys_command("MGET", self.keys, limits)? {
            Some(cmd) => Ok(PreparedCommand::Send(cmd)),
            None => Ok(PreparedCommand::ShortCircuit(Vec::new())),
        }
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        check_optional_values(wire, limits)
    }
}

/// 批量写入 MessagePack 值命令规格（`MSET`）。
pub(crate) struct MsetSpec<I, K, T> {
    /// 键值对迭代器。
    entries: I,
    /// 键与值类型标记。
    _marker: PhantomData<fn() -> (K, T)>,
}

impl<I, K, T> MsetSpec<I, K, T> {
    /// 构造 MessagePack `MSET` 规格。
    pub(crate) const fn new(entries: I) -> Self {
        Self {
            entries,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = (K, T)>, K: AsRef<[u8]>, T: Serialize> CommandSpec
    for MsetSpec<I, K, T>
{
    type Wire = ();
    type Output = ();

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let mut command: Option<Cmd> = None;
        let mut writer = LimitedWriter::new(limits.max_value_bytes);
        let mut total = 0usize;
        for (count, (key_value, value)) in self.entries.into_iter().enumerate() {
            if count >= limits.max_batch_items {
                return Err(RedisError::ValueTooLarge {
                    limit: limits.max_batch_items,
                });
            }
            let key_value = validate_key(&key_value, limits)?;
            let encoded = writer.encode_into(&value)?;
            total = add_batch_bytes(total, key_value.len(), limits)?;
            total = add_batch_bytes(total, encoded.len(), limits)?;
            command
                .get_or_insert_with(|| redis_cmd("MSET"))
                .arg(key_value)
                .arg(encoded);
        }
        let Some(command) = command else {
            return Ok(PreparedCommand::ShortCircuit(()));
        };
        // 仅按步长 2 提取 key，避免 value 中的 `{...}` 干扰 Cluster 槽位计算。
        check_key_slots(command_key_args(&command, 2), limits)?;
        Ok(PreparedCommand::Send(command))
    }

    fn decode((): Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(())
    }
}

/// 批量写入 raw 字节命令规格（`MSET` bytes）。
pub(crate) struct MsetBytesSpec<I, K, V> {
    /// 键值对迭代器。
    entries: I,
    /// 键与值类型标记。
    _marker: PhantomData<fn() -> (K, V)>,
}

impl<I, K, V> MsetBytesSpec<I, K, V> {
    /// 构造 raw 字节 `MSET` 规格。
    pub(crate) const fn new(entries: I) -> Self {
        Self {
            entries,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = (K, V)>, K: AsRef<[u8]>, V: AsRef<[u8]>> CommandSpec
    for MsetBytesSpec<I, K, V>
{
    type Wire = ();
    type Output = ();

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let mut command: Option<Cmd> = None;
        let mut total = 0usize;
        for (count, (key_value, value)) in self.entries.into_iter().enumerate() {
            if count >= limits.max_batch_items {
                return Err(RedisError::ValueTooLarge {
                    limit: limits.max_batch_items,
                });
            }
            let key_value = validate_key(&key_value, limits)?;
            let raw = codec::raw(&value, limits.max_value_bytes)?;
            total = add_batch_bytes(total, key_value.len(), limits)?;
            total = add_batch_bytes(total, raw.len(), limits)?;
            command
                .get_or_insert_with(|| redis_cmd("MSET"))
                .arg(key_value)
                .arg(raw);
        }
        let Some(command) = command else {
            return Ok(PreparedCommand::ShortCircuit(()));
        };
        check_key_slots(command_key_args(&command, 2), limits)?;
        Ok(PreparedCommand::Send(command))
    }

    fn decode((): Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(())
    }
}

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

/// 批量 MessagePack `HSET` 命令规格。
pub(crate) struct HsetManySpec<I, K, F, T> {
    /// Hash 键。
    key: K,
    /// 字段-值对迭代器。
    entries: I,
    /// 字段与值类型标记。
    _marker: PhantomData<fn() -> (F, T)>,
}

impl<I, K, F, T> HsetManySpec<I, K, F, T> {
    /// 构造批量 MessagePack `HSET` 规格。
    pub(crate) const fn new(key: K, entries: I) -> Self {
        Self {
            key,
            entries,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = (F, T)>, K: AsRef<[u8]>, F: AsRef<[u8]>, T: Serialize> CommandSpec
    for HsetManySpec<I, K, F, T>
{
    type Wire = u64;
    type Output = u64;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key_value = validate_key(&self.key, limits)?;
        let mut command: Option<Cmd> = None;
        let mut writer = LimitedWriter::new(limits.max_value_bytes);
        let mut total = key_value.len();
        for (count, (field_value, value)) in self.entries.into_iter().enumerate() {
            if count >= limits.max_batch_items {
                return Err(RedisError::ValueTooLarge {
                    limit: limits.max_batch_items,
                });
            }
            let field_value = validate_field(&field_value, limits)?;
            let encoded = writer.encode_into(&value)?;
            total = add_batch_bytes(total, field_value.len(), limits)?;
            total = add_batch_bytes(total, encoded.len(), limits)?;
            command
                .get_or_insert_with(|| {
                    let mut cmd = redis_cmd("HSET");
                    cmd.arg(key_value);
                    cmd
                })
                .arg(field_value)
                .arg(encoded);
        }
        match command {
            Some(cmd) => Ok(PreparedCommand::Send(cmd)),
            None => Ok(PreparedCommand::ShortCircuit(0)),
        }
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}

/// 批量 raw 字节 `HSET` 命令规格。
pub(crate) struct HsetManyBytesSpec<I, K, F, V> {
    /// Hash 键。
    key: K,
    /// 字段-原始值对迭代器。
    entries: I,
    /// 字段与值类型标记。
    _marker: PhantomData<fn() -> (F, V)>,
}

impl<I, K, F, V> HsetManyBytesSpec<I, K, F, V> {
    /// 构造批量 raw `HSET` 规格。
    pub(crate) const fn new(key: K, entries: I) -> Self {
        Self {
            key,
            entries,
            _marker: PhantomData,
        }
    }
}

impl<I: IntoIterator<Item = (F, V)>, K: AsRef<[u8]>, F: AsRef<[u8]>, V: AsRef<[u8]>> CommandSpec
    for HsetManyBytesSpec<I, K, F, V>
{
    type Wire = u64;
    type Output = u64;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key_value = validate_key(&self.key, limits)?;
        let mut command: Option<Cmd> = None;
        let mut total = key_value.len();
        for (count, (field_value, value)) in self.entries.into_iter().enumerate() {
            if count >= limits.max_batch_items {
                return Err(RedisError::ValueTooLarge {
                    limit: limits.max_batch_items,
                });
            }
            let field_value = validate_field(&field_value, limits)?;
            let raw = codec::raw(&value, limits.max_value_bytes)?;
            total = add_batch_bytes(total, field_value.len(), limits)?;
            total = add_batch_bytes(total, raw.len(), limits)?;
            command
                .get_or_insert_with(|| {
                    let mut cmd = redis_cmd("HSET");
                    cmd.arg(key_value);
                    cmd
                })
                .arg(field_value)
                .arg(raw);
        }
        match command {
            Some(cmd) => Ok(PreparedCommand::Send(cmd)),
            None => Ok(PreparedCommand::ShortCircuit(0)),
        }
    }

    fn decode(wire: Self::Wire, _limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        Ok(wire)
    }
}

/// `LRANGE` 列表读取命令规格（含非负闭区间本地项数预检）。
pub(crate) struct LrangeSpec<K, T> {
    /// 列表键。
    key: K,
    /// 起始下标（可为负）。
    start: isize,
    /// 结束下标（含，可为负）。
    stop: isize,
    /// 目标解码类型标记。
    _marker: PhantomData<fn() -> T>,
}

impl<K, T> LrangeSpec<K, T> {
    /// 构造 `LRANGE` 规格。
    pub(crate) const fn new(key: K, start: isize, stop: isize) -> Self {
        Self {
            key,
            start,
            stop,
            _marker: PhantomData,
        }
    }
}

impl<K: AsRef<[u8]>, T: DeserializeOwned> CommandSpec for LrangeSpec<K, T> {
    type Wire = Vec<Vec<u8>>;
    type Output = Vec<T>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        if self.start >= 0 && self.stop >= self.start {
            let count = (self.stop as usize - self.start as usize) + 1;
            if count > limits.max_collection_items {
                return Err(RedisError::CollectionTooLarge {
                    limit: limits.max_collection_items,
                });
            }
        }
        let mut cmd = redis_cmd("LRANGE");
        cmd.arg(key).arg(self.start).arg(self.stop);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        decode_collection(wire, limits)
    }
}

/// `SMEMBERS` 集合全量读取命令规格。
pub(crate) struct SmembersSpec<K, T> {
    /// 集合键。
    key: K,
    /// 目标解码类型标记。
    _marker: PhantomData<fn() -> T>,
}

impl<K, T> SmembersSpec<K, T> {
    /// 构造 `SMEMBERS` 规格。
    pub(crate) const fn new(key: K) -> Self {
        Self {
            key,
            _marker: PhantomData,
        }
    }
}

impl<K: AsRef<[u8]>, T: DeserializeOwned> CommandSpec for SmembersSpec<K, T> {
    type Wire = Vec<Vec<u8>>;
    type Output = Vec<T>;

    fn validate_and_encode(
        self,
        limits: &RedisLimits,
    ) -> Result<PreparedCommand<Self::Output>, RedisError> {
        let key = validate_key(&self.key, limits)?;
        let mut cmd = redis_cmd("SMEMBERS");
        cmd.arg(key);
        Ok(PreparedCommand::Send(cmd))
    }

    fn decode(wire: Self::Wire, limits: &RedisLimits) -> Result<Self::Output, RedisError> {
        decode_collection(wire, limits)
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
