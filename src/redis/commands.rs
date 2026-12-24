use std::time::Duration;

#[cfg(feature = "redis-cluster")]
use ::redis::cluster_routing::Slot;
use serde::{Serialize, de::DeserializeOwned};

use super::{codec, config::RedisConfig, error::RedisError};

/// 在全部输入校验通过后，拒绝 Cluster 多 key 命令被上游拆成非原子的跨 slot 操作。
/// 单机没有 slot 限制；使用上游算法处理二进制 key 与 Redis hash tag。
pub(crate) fn check_key_slots<'a>(
    keys: impl IntoIterator<Item = &'a [u8]>,
    config: &RedisConfig,
) -> Result<(), RedisError> {
    #[cfg(feature = "redis-cluster")]
    if config.is_cluster() {
        // 比较 slot 而非节点地址：同一节点可能同时负责多个仍不可组成原子命令的 slot。
        let mut slots = keys.into_iter().map(Slot::for_key);
        if slots
            .next()
            .is_some_and(|first| slots.any(|slot| slot != first))
        {
            return Err(RedisError::CrossSlot);
        }
    }
    #[cfg(not(feature = "redis-cluster"))]
    let _ = (keys, config);
    Ok(())
}

/// 校验一个非空 key 的字节预算并返回原借用切片，不提前复制。
pub(crate) fn key<'a, T: AsRef<[u8]> + ?Sized>(
    value: &'a T,
    config: &RedisConfig,
) -> Result<&'a [u8], RedisError> {
    validate_non_empty(value.as_ref(), config.max_key_bytes, RedisError::InvalidKey)
}

/// 校验一个非空 Hash field 并返回原借用切片，沿用 key 字节预算但保留独立错误分类。
pub(crate) fn field<'a, T: AsRef<[u8]> + ?Sized>(
    value: &'a T,
    config: &RedisConfig,
) -> Result<&'a [u8], RedisError> {
    validate_non_empty(
        value.as_ref(),
        config.max_key_bytes,
        RedisError::InvalidField,
    )
}

/// 校验非空且不超过上限的字节切片；用于 key 与 Hash field 共享校验逻辑。
pub(crate) fn validate_non_empty(
    value: &[u8],
    max_bytes: usize,
    error: RedisError,
) -> Result<&[u8], RedisError> {
    if value.is_empty() || value.len() > max_bytes {
        return Err(error);
    }
    Ok(value)
}

/// 使用当前单值预算执行有界 MessagePack 序列化。
pub(crate) fn encoded<T: Serialize>(
    value: &T,
    config: &RedisConfig,
) -> Result<Vec<u8>, RedisError> {
    // 编码器在写入过程中执行字节预算检查，避免先产生无界编码结果。
    codec::encode(value, config.max_value_bytes)
}

/// 按单值字节预算检查并返回 raw 借用切片，不改变二进制内容。
pub(crate) fn raw<'a, T: AsRef<[u8]> + ?Sized>(
    value: &'a T,
    config: &RedisConfig,
) -> Result<&'a [u8], RedisError> {
    // raw 校验由 codec 统一执行，调用方无需额外分配临时缓冲。
    codec::raw(value, config.max_value_bytes)
}

/// 按既定顺序装配一个固定名称的命令；参数已经由调用方校验。
pub(crate) fn command<I, A>(name: &'static str, args: I) -> ::redis::Cmd
where
    I: IntoIterator<Item = A>,
    A: AsRef<[u8]>,
{
    // 每项保持独立 RESP 参数，不能把二进制值拼接成命令文本。
    let mut command = ::redis::cmd(name);
    for arg in args {
        command.arg(arg.as_ref());
    }
    command
}

/// 累计批量参数有效载荷字节数，拒绝整数溢出和配置预算超限。
pub(crate) fn add_batch_bytes(
    current: usize,
    additional: usize,
    config: &RedisConfig,
) -> Result<usize, RedisError> {
    add_bounded_bytes(current, additional, config.max_batch_bytes)
}

/// 累计事务的 RESP 编码字节数，失败时不更新调用方的排队状态。
pub(crate) fn add_transaction_bytes(
    current: usize,
    additional: usize,
    limit: usize,
) -> Result<usize, RedisError> {
    add_bounded_bytes(current, additional, limit)
}

/// 带溢出与上限保护的累计字节加法；批量参数与事务共用同一预算拒绝语义。
fn add_bounded_bytes(current: usize, additional: usize, limit: usize) -> Result<usize, RedisError> {
    // 溢出与超预算统一视为输入过大；返回成功后调用方才推进累计状态。
    let total = current
        .checked_add(additional)
        .ok_or(RedisError::ValueTooLarge { limit })?;
    if total > limit {
        return Err(RedisError::ValueTooLarge { limit });
    }
    Ok(total)
}

/// 检查已经由后端接收的单值响应大小；此限制不是网络解析器的分配上限。
pub(crate) fn check_value_response(bytes: &[u8], config: &RedisConfig) -> Result<(), RedisError> {
    // 后端已经拥有这些响应字节；这里只决定该值能否进入公开返回结果。
    if bytes.len() > config.max_value_bytes {
        Err(RedisError::ValueTooLarge {
            limit: config.max_value_bytes,
        })
    } else {
        Ok(())
    }
}

/// 先检查单值，再累计多值响应字节预算，保留单值错误优先级。
pub(crate) fn add_response_bytes(
    current: usize,
    bytes: &[u8],
    config: &RedisConfig,
) -> Result<usize, RedisError> {
    // 先维持单值限制，再使用 checked_add 维护整批响应预算。
    check_value_response(bytes, config)?;
    let total = current
        .checked_add(bytes.len())
        .ok_or(RedisError::ResponseTooLarge {
            limit: config.max_response_bytes,
        })?;
    if total > config.max_response_bytes {
        return Err(RedisError::ResponseTooLarge {
            limit: config.max_response_bytes,
        });
    }
    Ok(total)
}

/// 对可在本地计算的非负列表闭区间预检项数；其他区间由响应检查兜底。
pub(crate) fn check_lrange_request(
    start: isize,
    stop: isize,
    config: &RedisConfig,
) -> Result<(), RedisError> {
    // 负下标依赖远端列表长度，无法精确预估；非负闭区间差值不超过 isize::MAX，加 1 在 usize 下必不溢出。
    if start >= 0 && stop >= start {
        let count = (stop as usize - start as usize) + 1;
        if count > config.max_collection_items {
            return Err(RedisError::CollectionTooLarge {
                limit: config.max_collection_items,
            });
        }
    }
    Ok(())
}

/// 将正 duration 向上取整为 Redis TTL 毫秒，拒绝不能表示为 i64 的值。
pub(crate) fn duration_millis(duration: Duration) -> Result<i64, RedisError> {
    if duration.is_zero() {
        return Err(RedisError::invalid_config("ttl"));
    }
    // 向上取整避免正但不足一个单位的 TTL 变成零，并检查后端整数可表示性。
    let millis = duration.as_nanos().div_ceil(1_000_000);
    i64::try_from(millis).map_err(|_| RedisError::invalid_config("ttl"))
}

/// 将正 duration 向上取整为 Redis TTL 秒数，拒绝不能表示为 i64 的值。
pub(crate) fn duration_seconds(duration: Duration) -> Result<i64, RedisError> {
    if duration.is_zero() {
        return Err(RedisError::invalid_config("ttl"));
    }
    // 向上取整避免正但不足一个单位的 TTL 变成零，并检查后端整数可表示性。
    let seconds = duration.as_nanos().div_ceil(1_000_000_000);
    i64::try_from(seconds).map_err(|_| RedisError::invalid_config("ttl"))
}

/// 校验单个 key 并装配单参数命令（供同步/异步客户端共用）。
pub(crate) fn key_command<K: AsRef<[u8]>>(
    name: &'static str,
    key_value: K,
    config: &RedisConfig,
) -> Result<::redis::Cmd, RedisError> {
    let key_value = key(&key_value, config)?;
    Ok(command(name, [key_value]))
}

/// 校验单个 key 与 MessagePack 编码值并装配双参数命令。
pub(crate) fn key_encoded_command<K: AsRef<[u8]>, T: Serialize>(
    name: &'static str,
    key_value: K,
    value: &T,
    config: &RedisConfig,
) -> Result<::redis::Cmd, RedisError> {
    let key_value = key(&key_value, config)?;
    let value = encoded(value, config)?;
    Ok(command(name, [key_value, value.as_slice()]))
}

/// 校验单个 key 与 raw 字节值并装配双参数命令。
pub(crate) fn key_raw_command<K: AsRef<[u8]>, V: AsRef<[u8]>>(
    name: &'static str,
    key_value: K,
    value: V,
    config: &RedisConfig,
) -> Result<::redis::Cmd, RedisError> {
    let key_value = key(&key_value, config)?;
    let value = raw(&value, config)?;
    Ok(command(name, [key_value, value]))
}

/// 校验 key、整数参数并装配双参数命令（如 `EXPIRE`/`PEXPIRE`/`INCRBY`/`DECRBY`）。
pub(crate) fn key_int_command<K: AsRef<[u8]>>(
    name: &'static str,
    key_value: K,
    argument: i64,
    config: &RedisConfig,
) -> Result<::redis::Cmd, RedisError> {
    let key_value = key(&key_value, config)?;
    let mut cmd = ::redis::cmd(name);
    cmd.arg(key_value).arg(argument);
    Ok(cmd)
}

/// 装配带可选 `PX` 与 `NX` 选项的原子 `SET` 命令；调用方须已完成输入校验。
pub(crate) fn set_with_options_command(
    key_value: &[u8],
    value: &[u8],
    ttl_millis: Option<i64>,
    nx: bool,
) -> ::redis::Cmd {
    let mut cmd = ::redis::cmd("SET");
    cmd.arg(key_value).arg(value);
    if let Some(millis) = ttl_millis {
        cmd.arg("PX").arg(millis);
    }
    if nx {
        cmd.arg("NX");
    }
    cmd
}

/// 校验 key、MessagePack 值与可选毫秒 TTL 并装配原子 `SET` 命令。
pub(crate) fn set_encoded_command<K: AsRef<[u8]>, T: Serialize>(
    key_value: K,
    value: &T,
    ttl: Option<Duration>,
    nx: bool,
    config: &RedisConfig,
) -> Result<::redis::Cmd, RedisError> {
    let key_value = key(&key_value, config)?;
    let value = encoded(value, config)?;
    let millis = ttl.map(duration_millis).transpose()?;
    Ok(set_with_options_command(
        key_value,
        value.as_slice(),
        millis,
        nx,
    ))
}

/// 校验 key、raw 字节与可选毫秒 TTL 并装配原子 `SET` 命令。
pub(crate) fn set_raw_command<K: AsRef<[u8]>, V: AsRef<[u8]>>(
    key_value: K,
    value: V,
    ttl: Option<Duration>,
    nx: bool,
    config: &RedisConfig,
) -> Result<::redis::Cmd, RedisError> {
    let key_value = key(&key_value, config)?;
    let value = raw(&value, config)?;
    let millis = ttl.map(duration_millis).transpose()?;
    Ok(set_with_options_command(key_value, value, millis, nx))
}

/// 校验 key 与非负范围项数上限并装配 `LRANGE` 命令。
pub(crate) fn lrange_command<K: AsRef<[u8]>>(
    key_value: K,
    start: isize,
    stop: isize,
    config: &RedisConfig,
) -> Result<::redis::Cmd, RedisError> {
    let key_value = key(&key_value, config)?;
    check_lrange_request(start, stop, config)?;
    let mut cmd = ::redis::cmd("LRANGE");
    cmd.arg(key_value).arg(start).arg(stop);
    Ok(cmd)
}

/// 校验 key 与 Hash field 并装配双参数 Hash 命令（如 `HGET`/`HDEL`/`HEXISTS`）。
pub(crate) fn hash_field_command<K: AsRef<[u8]>, F: AsRef<[u8]>>(
    name: &'static str,
    key_value: K,
    field_value: F,
    config: &RedisConfig,
) -> Result<::redis::Cmd, RedisError> {
    let key_value = key(&key_value, config)?;
    let field_value = field(&field_value, config)?;
    Ok(command(name, [key_value, field_value]))
}

/// 校验 key、Hash field 与 MessagePack 值并装配单字段 `HSET` 命令。
pub(crate) fn hash_set_encoded_command<K: AsRef<[u8]>, F: AsRef<[u8]>, T: Serialize>(
    key_value: K,
    field_value: F,
    value: &T,
    config: &RedisConfig,
) -> Result<::redis::Cmd, RedisError> {
    let key_value = key(&key_value, config)?;
    let field_value = field(&field_value, config)?;
    let value = encoded(value, config)?;
    Ok(command("HSET", [key_value, field_value, value.as_slice()]))
}

/// 校验 key、Hash field 与 raw 字节并装配单字段 `HSET` 命令。
pub(crate) fn hash_set_raw_command<K: AsRef<[u8]>, F: AsRef<[u8]>, V: AsRef<[u8]>>(
    key_value: K,
    field_value: F,
    value: V,
    config: &RedisConfig,
) -> Result<::redis::Cmd, RedisError> {
    let key_value = key(&key_value, config)?;
    let field_value = field(&field_value, config)?;
    let value = raw(&value, config)?;
    Ok(command("HSET", [key_value, field_value, value]))
}

/// 校验可选单值字节预算并反序列化 MessagePack 值；`None` 原样保留。
pub(crate) fn decode_optional_value<T: DeserializeOwned>(
    value: Option<Vec<u8>>,
    config: &RedisConfig,
) -> Result<Option<T>, RedisError> {
    value
        .map(|bytes| codec::decode(&bytes, config.max_value_bytes))
        .transpose()
}

/// 校验可选单值 raw 字节预算；`None` 原样保留。
pub(crate) fn check_optional_value(
    value: Option<Vec<u8>>,
    config: &RedisConfig,
) -> Result<Option<Vec<u8>>, RedisError> {
    value
        .map(|bytes| check_value_response(&bytes, config).map(|()| bytes))
        .transpose()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use redis_test::{MockCmd, MockRedisConnection};

    use super::{check_lrange_request, command, duration_millis, duration_seconds};
    use crate::redis::{RedisConfig, RedisError};

    #[test]
    fn ttl_conversions_round_up_and_reject_overflow() {
        assert_eq!(duration_millis(Duration::from_nanos(1)).unwrap(), 1);
        assert_eq!(duration_seconds(Duration::from_millis(1)).unwrap(), 1);
        assert_eq!(
            duration_millis(Duration::ZERO),
            Err(RedisError::InvalidConfig { field: "ttl" })
        );
        assert_eq!(
            duration_millis(Duration::MAX),
            Err(RedisError::InvalidConfig { field: "ttl" })
        );
        assert_eq!(
            duration_seconds(Duration::MAX),
            Err(RedisError::InvalidConfig { field: "ttl" })
        );
    }

    #[test]
    fn lrange_prechecks_only_calculable_nonnegative_ranges() {
        let config = RedisConfig::single("redis://127.0.0.1:6379/0")
            .unwrap()
            .with_max_collection_items(2)
            .unwrap();
        assert_eq!(
            check_lrange_request(0, 2, &config),
            Err(RedisError::CollectionTooLarge { limit: 2 })
        );
        assert!(check_lrange_request(-3, -1, &config).is_ok());
        assert!(check_lrange_request(-3, 1, &config).is_ok());
    }

    #[test]
    fn command_adapter_preserves_binary_arguments_and_response_conversion() {
        let mut connection = MockRedisConnection::new([
            MockCmd::new(
                ::redis::cmd("SET")
                    .arg("binary-key")
                    .arg(&[0_u8, 255, 1][..]),
                Ok(""),
            ),
            MockCmd::new(::redis::cmd("PTTL").arg("binary-key"), Ok(42_i64)),
        ])
        .assert_all_commands_consumed();

        command("SET", [b"binary-key".to_vec(), vec![0_u8, 255, 1]])
            .exec(&mut connection)
            .expect("mock SET command should match");
        let ttl: i64 = command("PTTL", [b"binary-key".to_vec()])
            .query(&mut connection)
            .expect("mock PTTL response should convert");
        assert_eq!(ttl, 42);
    }
}
