use std::{fmt, time::Duration};

use ::redis::Arg;
use serde::Serialize;

use super::{
    codec,
    commands::{
        add_transaction_bytes, command, duration_millis, duration_seconds, validate_non_empty,
    },
    config::RedisConfig,
    error::RedisError,
};

/// 单机 Redis 原子事务的本地排队上下文。
///
/// 该类型不持有连接，排队方法只做参数校验和 MessagePack 编码；网络操作在
/// [`crate::redis::RedisClient::transaction`] 或 `transaction_async` 的 callback 返回后才发生。
/// 第一阶段不提供读取、`WATCH`、CAS、自动重试或 callback 重放语义。
pub struct RedisTransaction {
    commands: Vec<::redis::Cmd>,
    encoded_bytes: usize,
    max_commands: usize,
    max_bytes: usize,
    max_value_bytes: usize,
    max_key_bytes: usize,
}

impl fmt::Debug for RedisTransaction {
    /// 仅输出已排队命令数、字节数与预算上限，禁止回显命令键名或负载内容。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisTransaction")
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
    pub(crate) fn new(config: &RedisConfig) -> Self {
        Self {
            commands: Vec::new(),
            encoded_bytes: 0,
            max_commands: config.max_transaction_commands,
            max_bytes: config.max_transaction_bytes,
            max_value_bytes: config.max_value_bytes,
            max_key_bytes: config.max_key_bytes,
        }
    }

    /// 排队一个 MessagePack `SET`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::redis::RedisTransaction;
    ///
    /// let _ = RedisTransaction::set::<&str, u8>;
    /// ```
    pub fn set<K: AsRef<[u8]>, T: Serialize>(
        &mut self,
        key_value: K,
        value: T,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let value = codec::encode(&value, self.max_value_bytes)?;
        self.push(command("SET", [key_value, value.as_slice()]))
    }

    /// 排队一个带毫秒 TTL 的 MessagePack `SET`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::redis::RedisTransaction;
    ///
    /// let _ = RedisTransaction::set_with_expiry::<&str, u8>;
    /// ```
    pub fn set_with_expiry<K: AsRef<[u8]>, T: Serialize>(
        &mut self,
        key_value: K,
        value: T,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let value = codec::encode(&value, self.max_value_bytes)?;
        let millis = duration_millis(ttl)?;
        let mut command = ::redis::cmd("SET");
        command.arg(key_value).arg(value).arg("PX").arg(millis);
        self.push(command)
    }

    /// 排队一个 raw `SET`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::redis::RedisTransaction;
    ///
    /// let _ = RedisTransaction::set_bytes::<&str, Vec<u8>>;
    /// ```
    pub fn set_bytes<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &mut self,
        key_value: K,
        value: V,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let value = codec::raw(&value, self.max_value_bytes)?;
        self.push(command("SET", [key_value, value]))
    }

    /// 排队一个带毫秒 TTL 的 raw `SET`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::redis::RedisTransaction;
    ///
    /// let _ = RedisTransaction::set_bytes_with_expiry::<&str, Vec<u8>>;
    /// ```
    pub fn set_bytes_with_expiry<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &mut self,
        key_value: K,
        value: V,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let value = codec::raw(&value, self.max_value_bytes)?;
        let millis = duration_millis(ttl)?;
        let mut command = ::redis::cmd("SET");
        command.arg(key_value).arg(value).arg("PX").arg(millis);
        self.push(command)
    }

    /// 排队单 key `DEL`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::redis::RedisTransaction;
    ///
    /// let _ = RedisTransaction::delete::<&str>;
    /// ```
    pub fn delete<K: AsRef<[u8]>>(&mut self, key_value: K) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        self.push(command("DEL", [key_value]))
    }

    /// 排队 MessagePack `HSET`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::redis::RedisTransaction;
    ///
    /// let _ = RedisTransaction::hset::<&str, &str, u8>;
    /// ```
    pub fn hset<K: AsRef<[u8]>, F: AsRef<[u8]>, T: Serialize>(
        &mut self,
        key_value: K,
        field_value: F,
        value: T,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let field_value = self.field(&field_value)?;
        let value = codec::encode(&value, self.max_value_bytes)?;
        self.push(command("HSET", [key_value, field_value, value.as_slice()]))
    }

    /// 排队 raw `HSET`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::redis::RedisTransaction;
    ///
    /// let _ = RedisTransaction::hset_bytes::<&str, &str, Vec<u8>>;
    /// ```
    pub fn hset_bytes<K: AsRef<[u8]>, F: AsRef<[u8]>, V: AsRef<[u8]>>(
        &mut self,
        key_value: K,
        field_value: F,
        value: V,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let field_value = self.field(&field_value)?;
        let value = codec::raw(&value, self.max_value_bytes)?;
        self.push(command("HSET", [key_value, field_value, value]))
    }

    /// 排队单 field `HDEL`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::redis::RedisTransaction;
    ///
    /// let _ = RedisTransaction::hdel::<&str, &str>;
    /// ```
    pub fn hdel<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &mut self,
        key_value: K,
        field_value: F,
    ) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        let field_value = self.field(&field_value)?;
        self.push(command("HDEL", [key_value, field_value]))
    }

    /// 排队以秒为单位的 `EXPIRE`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::redis::RedisTransaction;
    ///
    /// let _ = RedisTransaction::expire::<&str>;
    /// ```
    pub fn expire<K: AsRef<[u8]>>(
        &mut self,
        key_value: K,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        let seconds = duration_seconds(ttl)?;
        let key_value = self.key(&key_value)?;
        let mut command = ::redis::cmd("EXPIRE");
        command.arg(key_value).arg(seconds);
        self.push(command)
    }

    /// 排队 `PERSIST`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::redis::RedisTransaction;
    ///
    /// let _ = RedisTransaction::persist::<&str>;
    /// ```
    pub fn persist<K: AsRef<[u8]>>(&mut self, key_value: K) -> Result<(), RedisError> {
        let key_value = self.key(&key_value)?;
        self.push(command("PERSIST", [key_value]))
    }

    /// 返回事务队列是否尚未加入任何命令。
    pub(crate) fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// 消费事务上下文并按排队顺序移交已校验命令，避免执行时重复克隆。
    pub(crate) fn into_commands(self) -> Vec<::redis::Cmd> {
        self.commands
    }

    /// 校验事务命令使用的 key，返回借用切片避免提前分配。
    fn key<'a, K: AsRef<[u8]> + ?Sized>(&self, value: &'a K) -> Result<&'a [u8], RedisError> {
        validate_non_empty(value.as_ref(), self.max_key_bytes, RedisError::InvalidKey)
    }

    /// 校验事务命令使用的 Hash field，返回借用切片避免提前分配。
    fn field<'a, F: AsRef<[u8]> + ?Sized>(&self, value: &'a F) -> Result<&'a [u8], RedisError> {
        validate_non_empty(value.as_ref(), self.max_key_bytes, RedisError::InvalidField)
    }

    /// 在命令数与 RESP 字节预算内将已构造命令入队。
    fn push(&mut self, command: ::redis::Cmd) -> Result<(), RedisError> {
        if self.commands.len() >= self.max_commands {
            return Err(RedisError::ValueTooLarge {
                limit: self.max_commands,
            });
        }
        // 直接按 RESP 帧格式计算字节数，无需调用 get_packed_command 整包分配临时缓冲。
        let bytes = packed_command_len(&command).ok_or(RedisError::ValueTooLarge {
            limit: self.max_bytes,
        })?;
        self.encoded_bytes = add_transaction_bytes(self.encoded_bytes, bytes, self.max_bytes)?;
        self.commands.push(command);
        Ok(())
    }
}

/// 零分配计算命令的 RESP 数组编码总字节数，与上游 `Cmd::get_packed_command().len()` 一致。
fn packed_command_len(command: &::redis::Cmd) -> Option<usize> {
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
            // 上游未来新增 Arg 变体时回退到精确编码长度，保持字节预算契约不变。
            _ => return Some(command.get_packed_command().len()),
        };
        // 每个参数格式为 "$<len>\r\n<bytes>\r\n"，固定包含 5 字节分隔符。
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
    use crate::redis::{RedisConfig, RedisError};

    #[test]
    fn transaction_queue_is_local_and_bounded() {
        let config = RedisConfig::single("redis://127.0.0.1:6379/0")
            .unwrap()
            .with_max_transaction_commands(1)
            .unwrap();
        let mut transaction = RedisTransaction::new(&config);
        transaction.set("key", "value").unwrap();
        assert_eq!(
            transaction.set("second", "value"),
            Err(RedisError::ValueTooLarge { limit: 1 })
        );

        let config = RedisConfig::single("redis://127.0.0.1:6379/0")
            .unwrap()
            .with_max_transaction_bytes(1)
            .unwrap();
        let mut transaction = RedisTransaction::new(&config);
        assert_eq!(
            transaction.set("key", "value"),
            Err(RedisError::ValueTooLarge { limit: 1 })
        );
    }

    #[test]
    fn invalid_ttl_does_not_queue_a_command() {
        let config = RedisConfig::single("redis://127.0.0.1:6379/0").unwrap();
        let mut transaction = RedisTransaction::new(&config);
        assert_eq!(
            transaction.set_with_expiry("key", "value", Duration::ZERO),
            Err(RedisError::InvalidConfig { field: "ttl" })
        );
        assert!(transaction.is_empty());
    }

    #[test]
    fn packed_command_len_matches_upstream_resp_encoding() {
        let config = RedisConfig::single("redis://127.0.0.1:6379/0").unwrap();
        let mut transaction = RedisTransaction::new(&config);
        transaction.set("k", "value").unwrap();
        transaction
            .set_with_expiry("k2", 1234_u64, Duration::from_millis(250))
            .unwrap();
        transaction.set_bytes("k3", b"").unwrap();
        transaction
            .set_bytes_with_expiry("k4", b"\x00\xff", Duration::from_secs(10))
            .unwrap();
        transaction.delete("k5").unwrap();
        transaction.hset("h", "f", vec![1_u8; 300]).unwrap();
        transaction.hset_bytes("h", "f2", b"raw").unwrap();
        transaction.hdel("h", "f2").unwrap();
        transaction.expire("k", Duration::from_secs(60)).unwrap();
        transaction.persist("k").unwrap();

        let expected: usize = transaction
            .commands
            .iter()
            .map(|cmd| cmd.get_packed_command().len())
            .sum();
        assert_eq!(transaction.encoded_bytes, expected);
    }

    #[test]
    fn transaction_debug_redacts_command_keys_and_values() {
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send_sync::<RedisTransaction>();
        let config = RedisConfig::single("redis://127.0.0.1:6379").unwrap();
        let mut transaction = RedisTransaction::new(&config);
        transaction
            .set_bytes("secret-redis-key", b"secret-redis-payload")
            .unwrap();
        let rendered = format!("{transaction:?}");
        assert!(!rendered.contains("secret-redis-key"));
        assert!(!rendered.contains("secret-redis-payload"));
        assert!(rendered.contains("command_count: 1"));
    }
}
