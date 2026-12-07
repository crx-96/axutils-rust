use ::redis::Arg;
use serde::Serialize;

use super::super::{codec::LimitedWriter, commands, config::RedisConfig, error::RedisError};

/// 将有界 key 列表直接装配为多 key 命令；输入错误优先于 Cluster slot 校验，空列表返回 `None`。
pub(super) fn build_keys_command<I, K>(
    name: &'static str,
    keys: I,
    config: &RedisConfig,
) -> Result<Option<::redis::Cmd>, RedisError>
where
    I: IntoIterator<Item = K>,
    K: AsRef<[u8]>,
{
    let mut command: Option<::redis::Cmd> = None;
    let mut total = 0usize;
    // 逐项检查数量、key 与累计字节并直接写入命令缓冲，避免中间 Vec<Vec<u8>> 分配。
    for (count, key_value) in keys.into_iter().enumerate() {
        if count >= config.max_batch_items {
            return Err(RedisError::ValueTooLarge {
                limit: config.max_batch_items,
            });
        }
        let key_value = commands::key(&key_value, config)?;
        total = commands::add_batch_bytes(total, key_value.len(), config)?;
        command
            .get_or_insert_with(|| ::redis::cmd(name))
            .arg(key_value);
    }
    let Some(command) = command else {
        return Ok(None);
    };
    // 所有输入预算检查通过后，从已装配命令中遍历 key 检查跨 slot，确保发送前不被上游分拆。
    commands::check_key_slots(command_key_args(&command, 1), config)?;
    Ok(Some(command))
}

/// 将 MessagePack `MSET` 的 key/value 对直接编码进命令缓冲，复用单个写入器并共享预算与 slot 边界。
pub(super) fn build_mset_command<I, K, T>(
    entries: I,
    config: &RedisConfig,
) -> Result<Option<::redis::Cmd>, RedisError>
where
    I: IntoIterator<Item = (K, T)>,
    K: AsRef<[u8]>,
    T: Serialize,
{
    let mut command: Option<::redis::Cmd> = None;
    let mut writer = LimitedWriter::new(config.max_value_bytes);
    let mut total = 0usize;
    // 数量预算按对计数，复用同一受限编码缓冲，只有 key/value 均合法才写入命令。
    for (count, (key_value, value)) in entries.into_iter().enumerate() {
        if count >= config.max_batch_items {
            return Err(RedisError::ValueTooLarge {
                limit: config.max_batch_items,
            });
        }
        let key_value = commands::key(&key_value, config)?;
        let encoded = writer.encode_into(&value)?;
        total = commands::add_batch_bytes(total, key_value.len(), config)?;
        total = commands::add_batch_bytes(total, encoded.len(), config)?;
        command
            .get_or_insert_with(|| ::redis::cmd("MSET"))
            .arg(key_value)
            .arg(encoded);
    }
    let Some(command) = command else {
        return Ok(None);
    };
    // 值不参与 slot 计算；仅提取步长为 2 的 key 切片，避免值中 hash tag 干扰路由判断。
    commands::check_key_slots(command_key_args(&command, 2), config)?;
    Ok(Some(command))
}

/// 将 raw `MSET` 参数对直接写入命令缓冲，保持字节原样并在全部本地预算检查后校验 key slot。
pub(super) fn build_mset_bytes_command<I, K, V>(
    entries: I,
    config: &RedisConfig,
) -> Result<Option<::redis::Cmd>, RedisError>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<[u8]>,
    V: AsRef<[u8]>,
{
    let mut command: Option<::redis::Cmd> = None;
    let mut total = 0usize;
    // 按 key/value 对控制迭代消费和有效载荷累计，不计 RESP 协议开销。
    for (count, (key_value, value)) in entries.into_iter().enumerate() {
        if count >= config.max_batch_items {
            return Err(RedisError::ValueTooLarge {
                limit: config.max_batch_items,
            });
        }
        let key_value = commands::key(&key_value, config)?;
        let value = commands::raw(&value, config)?;
        total = commands::add_batch_bytes(total, key_value.len(), config)?;
        total = commands::add_batch_bytes(total, value.len(), config)?;
        command
            .get_or_insert_with(|| ::redis::cmd("MSET"))
            .arg(key_value)
            .arg(value);
    }
    let Some(command) = command else {
        return Ok(None);
    };
    commands::check_key_slots(command_key_args(&command, 2), config)?;
    Ok(Some(command))
}

/// 构造单个 Hash 的 MessagePack `HSET` 命令；仅有一个 key，不需要多 key slot 校验。
pub(super) fn build_hset_command<I, K, F, T>(
    key_value: K,
    entries: I,
    config: &RedisConfig,
) -> Result<Option<::redis::Cmd>, RedisError>
where
    I: IntoIterator<Item = (F, T)>,
    K: AsRef<[u8]>,
    F: AsRef<[u8]>,
    T: Serialize,
{
    let key_value = commands::key(&key_value, config)?;
    let mut command: Option<::redis::Cmd> = None;
    let mut writer = LimitedWriter::new(config.max_value_bytes);
    let mut total = key_value.len();
    // 空 entries 只校验 key 并返回 None；非空时将 key 纳入批量字节预算并复用编码缓冲。
    for (count, (field_value, value)) in entries.into_iter().enumerate() {
        if count >= config.max_batch_items {
            return Err(RedisError::ValueTooLarge {
                limit: config.max_batch_items,
            });
        }
        let field_value = commands::field(&field_value, config)?;
        let encoded = writer.encode_into(&value)?;
        total = commands::add_batch_bytes(total, field_value.len(), config)?;
        total = commands::add_batch_bytes(total, encoded.len(), config)?;
        command
            .get_or_insert_with(|| {
                let mut cmd = ::redis::cmd("HSET");
                cmd.arg(key_value);
                cmd
            })
            .arg(field_value)
            .arg(encoded);
    }
    Ok(command)
}

/// 构造单个 Hash 的 raw `HSET` 命令；与编码版本保持数量及字节预算的检查顺序。
pub(super) fn build_hset_bytes_command<I, K, F, V>(
    key_value: K,
    entries: I,
    config: &RedisConfig,
) -> Result<Option<::redis::Cmd>, RedisError>
where
    I: IntoIterator<Item = (F, V)>,
    K: AsRef<[u8]>,
    F: AsRef<[u8]>,
    V: AsRef<[u8]>,
{
    let key_value = commands::key(&key_value, config)?;
    let mut command: Option<::redis::Cmd> = None;
    let mut total = key_value.len();
    // 数量只计算 field/value 对，整个 Hash key 的字节仍计入非空批次预算。
    for (count, (field_value, value)) in entries.into_iter().enumerate() {
        if count >= config.max_batch_items {
            return Err(RedisError::ValueTooLarge {
                limit: config.max_batch_items,
            });
        }
        let field_value = commands::field(&field_value, config)?;
        let value = commands::raw(&value, config)?;
        total = commands::add_batch_bytes(total, field_value.len(), config)?;
        total = commands::add_batch_bytes(total, value.len(), config)?;
        command
            .get_or_insert_with(|| {
                let mut cmd = ::redis::cmd("HSET");
                cmd.arg(key_value);
                cmd
            })
            .arg(field_value)
            .arg(value);
    }
    Ok(command)
}

/// 跳过命令名并按固定步长提取命令中的二进制 key 参数，供 Cluster 跨 slot 校验复用。
fn command_key_args(command: &::redis::Cmd, step: usize) -> impl Iterator<Item = &[u8]> {
    command
        .args_iter()
        .skip(1)
        .step_by(step)
        .filter_map(|arg| match arg {
            Arg::Simple(bytes) => Some(bytes),
            _ => None,
        })
}
