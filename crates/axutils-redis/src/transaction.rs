//! 单机 Redis 原子 `MULTI/EXEC` 事务的本地有界命令排队上下文。
//!
//! 排队方法仅执行本地参数校验、MessagePack 编码与 RESP 字节预算累计，不持有连接也不访问网络；
//! 事务仅在 `RedisClient::transaction` 或 `AsyncRedisClient::transaction` 回调成功返回后下发。

use std::{fmt, time::Duration};

use redis::{Arg, Cmd, cmd as redis_cmd};
use serde::Serialize;

#[cfg(any(feature = "sync", feature = "async", test))]
use crate::config::RedisLimits;
use crate::{codec, error::RedisError};

/// 单机 Redis 原子事务的本地排队上下文。
///
/// 该类型不持有连接，排队方法只做参数校验、MessagePack 编码与命令/字节预算检查；
/// 网络传输在回调成功返回后才发生。不提供读取、`WATCH`、CAS、自动重试或回调重放语义。
pub struct RedisTransaction {
    /// 已通过校验并按调用顺序排队的底层 Redis 命令列表。
    commands: Vec<Cmd>,
    /// 已排队命令的 RESP 数组编码累计字节数。
    encoded_bytes: usize,
    /// 允许排队的最大命令数。
    max_commands: usize,
    /// 允许排队的最大 RESP 编码累计字节数。
    max_bytes: usize,
    /// 单值最大字节数。
    max_value_bytes: usize,
    /// 单个 key 或 Hash field 的最大字节数。
    max_key_bytes: usize,
}

impl fmt::Debug for RedisTransaction {
    /// 仅输出排队命令数、累计字节与预算上限，禁止回显键名或负载内容。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RedisTransaction")
            .field("command_count", &self.commands.len())
            .field("encoded_bytes", &self.encoded_bytes)
            .field("max_commands", &self.max_commands)
            .field("max_bytes", &self.max_bytes)
            .field("max_value_bytes", &self.max_value_bytes)
            .field("max_key_bytes", &self.max_key_bytes)
            .finish_non_exhaustive()
    }
}

impl RedisTransaction {
    /// 根据当前客户端不可变预算构造空事务上下文。
    #[cfg(any(feature = "sync", feature = "async", test))]
    pub(crate) const fn new(limits: &RedisLimits) -> Self {
        Self {
            commands: Vec::new(),
            encoded_bytes: 0,
            max_commands: limits.max_transaction_commands,
            max_bytes: limits.max_transaction_bytes,
            max_value_bytes: limits.max_value_bytes,
            max_key_bytes: limits.max_key_bytes,
        }
    }

    /// 排队一个 MessagePack `SET`。
    pub fn set<K: AsRef<[u8]>, T: Serialize>(
        &mut self,
        key_value: K,
        value: T,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let value = codec::encode(&value, self.max_value_bytes)?;
        let mut command = redis_cmd("SET");
        command.arg(key_value).arg(value.as_slice());
        self.push(command)
    }

    /// 排队一个带毫秒 TTL 的 MessagePack `SET ... PX`。
    pub fn set_with_expiry<K: AsRef<[u8]>, T: Serialize>(
        &mut self,
        key_value: K,
        value: T,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let value = codec::encode(&value, self.max_value_bytes)?;
        let millis = duration_millis(ttl)?;
        let mut command = redis_cmd("SET");
        command
            .arg(key_value)
            .arg(value.as_slice())
            .arg("PX")
            .arg(millis);
        self.push(command)
    }

    /// 排队一个 raw 字节 `SET`。
    pub fn set_bytes<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &mut self,
        key_value: K,
        value: V,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let value = codec::raw(&value, self.max_value_bytes)?;
        let mut command = redis_cmd("SET");
        command.arg(key_value).arg(value);
        self.push(command)
    }

    /// 排队一个带毫秒 TTL 的 raw 字节 `SET ... PX`。
    pub fn set_bytes_with_expiry<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &mut self,
        key_value: K,
        value: V,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let value = codec::raw(&value, self.max_value_bytes)?;
        let millis = duration_millis(ttl)?;
        let mut command = redis_cmd("SET");
        command.arg(key_value).arg(value).arg("PX").arg(millis);
        self.push(command)
    }

    /// 排队单 key `DEL`。
    pub fn delete<K: AsRef<[u8]>>(&mut self, key_value: K) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let mut command = redis_cmd("DEL");
        command.arg(key_value);
        self.push(command)
    }

    /// 排队 MessagePack `HSET`。
    pub fn hset<K: AsRef<[u8]>, F: AsRef<[u8]>, T: Serialize>(
        &mut self,
        key_value: K,
        field_value: F,
        value: T,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let field_value = self.field(&field_value)?;
        let value = codec::encode(&value, self.max_value_bytes)?;
        let mut command = redis_cmd("HSET");
        command
            .arg(key_value)
            .arg(field_value)
            .arg(value.as_slice());
        self.push(command)
    }

    /// 排队 raw 字节 `HSET`。
    pub fn hset_bytes<K: AsRef<[u8]>, F: AsRef<[u8]>, V: AsRef<[u8]>>(
        &mut self,
        key_value: K,
        field_value: F,
        value: V,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let field_value = self.field(&field_value)?;
        let value = codec::raw(&value, self.max_value_bytes)?;
        let mut command = redis_cmd("HSET");
        command.arg(key_value).arg(field_value).arg(value);
        self.push(command)
    }

    /// 排队单 field `HDEL`。
    pub fn hdel<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &mut self,
        key_value: K,
        field_value: F,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let field_value = self.field(&field_value)?;
        let mut command = redis_cmd("HDEL");
        command.arg(key_value).arg(field_value);
        self.push(command)
    }

    /// 排队以秒为单位的 `EXPIRE`。
    pub fn expire<K: AsRef<[u8]>>(
        &mut self,
        key_value: K,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        let seconds = duration_seconds(ttl)?;
        let key_value = self.key(&key_value)?;
        let mut command = redis_cmd("EXPIRE");
        command.arg(key_value).arg(seconds);
        self.push(command)
    }

    /// 排队以毫秒为单位的 `PEXPIRE`。
    pub fn pexpire<K: AsRef<[u8]>>(
        &mut self,
        key_value: K,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        let millis = duration_millis(ttl)?;
        let key_value = self.key(&key_value)?;
        let mut command = redis_cmd("PEXPIRE");
        command.arg(key_value).arg(millis);
        self.push(command)
    }

    /// 排队 `INCRBY`。
    pub fn incr_by<K: AsRef<[u8]>>(&mut self, key_value: K, delta: i64) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let mut command = redis_cmd("INCRBY");
        command.arg(key_value).arg(delta);
        self.push(command)
    }

    /// 排队 `DECRBY`。
    pub fn decr_by<K: AsRef<[u8]>>(&mut self, key_value: K, delta: i64) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let mut command = redis_cmd("DECRBY");
        command.arg(key_value).arg(delta);
        self.push(command)
    }

    /// 排队 `PERSIST`。
    pub fn persist<K: AsRef<[u8]>>(&mut self, key_value: K) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let mut command = redis_cmd("PERSIST");
        command.arg(key_value);
        self.push(command)
    }

    /// 返回当前已排队的命令数量。
    pub fn len(&self) -> usize {
        self.commands.len()
    }

    /// 返回事务队列是否尚未加入任何命令。
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// 消费事务上下文并按排队顺序移交已校验命令，避免执行阶段重复克隆。
    #[cfg(any(feature = "sync", feature = "async"))]
    pub(crate) fn into_commands(self) -> Vec<Cmd> {
        self.commands
    }

    /// 校验事务命令使用的 key，返回借用切片避免提前分配。
    fn key<'a, K: AsRef<[u8]> + ?Sized>(&self, value: &'a K) -> Result<&'a [u8], RedisError> {
        let slice = value.as_ref();
        if slice.is_empty() || slice.len() > self.max_key_bytes {
            return Err(RedisError::InvalidKey);
        }
        Ok(slice)
    }

    /// 校验事务命令使用的 Hash field，返回借用切片避免提前分配。
    fn field<'a, F: AsRef<[u8]> + ?Sized>(&self, value: &'a F) -> Result<&'a [u8], RedisError> {
        let slice = value.as_ref();
        if slice.is_empty() || slice.len() > self.max_key_bytes {
            return Err(RedisError::InvalidField);
        }
        Ok(slice)
    }

    /// 在命令数与 RESP 编码字节预算内将已构造命令入队。
    fn push(&mut self, command: Cmd) -> Result<(), RedisError> {
        if self.commands.len() >= self.max_commands {
            return Err(RedisError::ValueTooLarge {
                limit: self.max_commands,
            });
        }
        // 零分配计算 RESP 数组编码长度，无需为预算检查整包分配临时缓冲。
        let bytes = packed_command_len(&command).ok_or(RedisError::ValueTooLarge {
            limit: self.max_bytes,
        })?;
        let total = self
            .encoded_bytes
            .checked_add(bytes)
            .ok_or(RedisError::ValueTooLarge {
                limit: self.max_bytes,
            })?;
        if total > self.max_bytes {
            return Err(RedisError::ValueTooLarge {
                limit: self.max_bytes,
            });
        }
        self.encoded_bytes = total;
        self.commands.push(command);
        Ok(())
    }
}

/// 将正时长向上取整为毫秒 `i64`，拒绝零值与溢出。
pub(crate) fn duration_millis(duration: Duration) -> Result<i64, RedisError> {
    if duration.is_zero() {
        return Err(RedisError::invalid_config("ttl"));
    }
    let millis = duration.as_nanos().div_ceil(1_000_000);
    i64::try_from(millis).map_err(|_| RedisError::invalid_config("ttl"))
}

/// 将正时长向上取整为秒 `i64`，拒绝零值与溢出。
pub(crate) fn duration_seconds(duration: Duration) -> Result<i64, RedisError> {
    if duration.is_zero() {
        return Err(RedisError::invalid_config("ttl"));
    }
    let seconds = duration.as_nanos().div_ceil(1_000_000_000);
    i64::try_from(seconds).map_err(|_| RedisError::invalid_config("ttl"))
}

/// 零分配计算命令的 RESP 数组编码总字节数，与 `Cmd::get_packed_command().len()` 一致。
fn packed_command_len(command: &Cmd) -> Option<usize> {
    let args = command.args_iter();
    let argc = args.len();
    if argc == 0 {
        return Some(0);
    }
    // 数组头格式为 "*<argc>\r\n"。
    let mut total = 1usize.checked_add(decimal_digits(argc))?.checked_add(2)?;
    for arg in args {
        let len = match arg {
            Arg::Simple(bytes) => bytes.len(),
            Arg::Cursor => 1,
            _ => return Some(command.get_packed_command().len()),
        };
        // 每个参数格式为 "$<len>\r\n<bytes>\r\n"，固定含 5 字节分隔符。
        total = total
            .checked_add(5)?
            .checked_add(decimal_digits(len))?
            .checked_add(len)?;
    }
    Some(total)
}

/// 返回无符号整数的十进制 ASCII 位数。
fn decimal_digits(value: usize) -> usize {
    if value == 0 {
        1
    } else {
        value.ilog10() as usize + 1
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::RedisTransaction;
    use crate::{config::RedisConfig, error::RedisError};

    #[test]
    fn packed_command_len_matches_upstream_and_debug_is_redacted() {
        let config = RedisConfig::single("redis://127.0.0.1:6379/0").unwrap();
        let mut tx = RedisTransaction::new(&config.limits);
        tx.set("secret-key", "secret-val").unwrap();
        tx.set_with_expiry("k2", 42_u64, Duration::from_millis(10))
            .unwrap();
        tx.set_bytes("k3", b"").unwrap();
        tx.set_bytes_with_expiry("k4", b"\x00\xff", Duration::from_secs(5))
            .unwrap();
        tx.delete("k5").unwrap();
        tx.hset("h", "f", vec![1_u8; 64]).unwrap();
        tx.hset_bytes("h", "f2", b"raw").unwrap();
        tx.hdel("h", "f2").unwrap();
        tx.expire("k2", Duration::from_secs(10)).unwrap();
        tx.persist("k2").unwrap();

        assert_eq!(tx.len(), 10);
        let expected: usize = tx
            .commands
            .iter()
            .map(|cmd| cmd.get_packed_command().len())
            .sum();
        assert_eq!(tx.encoded_bytes, expected);

        let rendered = format!("{tx:?}");
        assert!(!rendered.contains("secret-key"));
        assert!(!rendered.contains("secret-val"));
        assert!(rendered.contains("command_count: 10"));

        assert_eq!(tx.set("", 1_u8), Err(RedisError::InvalidKey));
        assert_eq!(tx.hdel("h", ""), Err(RedisError::InvalidField));
        assert_eq!(
            tx.set_with_expiry("k", 1_u8, Duration::ZERO),
            Err(RedisError::InvalidConfig { field: "ttl" })
        );
    }
}
