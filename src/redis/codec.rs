//! Redis MessagePack 编解码。
//!
//! `rmp-serde` 的默认反序列化递归预算约为 1024 层；本 crate 不额外开放调整该后端预算。
//! `RedisConfig::max_value_bytes` 仍限制编码和响应字节数，调用方应避免把不可信的深层对象
//! 直接作为 MessagePack 值交给 Redis。

use rmp_serde::Serializer as MessagePackSerializer;
use serde::{Serialize, de::DeserializeOwned};

use super::error::RedisError;

/// 将值编码为受限的 MessagePack 字节。
pub(crate) fn encode<T: Serialize>(value: &T, limit: usize) -> Result<Vec<u8>, RedisError> {
    let mut writer = LimitedWriter::new(limit);
    writer.encode_into(value)?;
    Ok(writer.into_inner())
}

/// 将 Redis 返回的 MessagePack 字节解码为拥有型值。
pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8], limit: usize) -> Result<T, RedisError> {
    if bytes.len() > limit {
        return Err(RedisError::ValueTooLarge { limit });
    }
    decode_unchecked(bytes)
}

/// 将已通过单值字节预算校验的 MessagePack 字节解码为拥有型值。
pub(crate) fn decode_unchecked<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, RedisError> {
    rmp_serde::from_slice(bytes).map_err(|_| RedisError::Deserialize)
}

/// 校验 raw 值的字节上限并返回原借用切片，避免无意义拷贝。
pub(crate) fn raw<T: AsRef<[u8]> + ?Sized>(bytes: &T, limit: usize) -> Result<&[u8], RedisError> {
    let bytes = bytes.as_ref();
    if bytes.len() > limit {
        return Err(RedisError::ValueTooLarge { limit });
    }
    Ok(bytes)
}

/// 带硬字节上限且可复用的 MessagePack 写入缓冲。
pub(crate) struct LimitedWriter {
    /// 复用字节缓冲区，单次编码前清空。
    bytes: Vec<u8>,
    /// 单次编码允许写入的最大字节数。
    limit: usize,
    /// 记录最近一次写入是否因触达上限而中止。
    exceeded: bool,
}

impl LimitedWriter {
    /// 创建按上限约束且初始容量适中的写入缓冲，避免小值预分配过大内存。
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(limit.min(256)),
            limit,
            exceeded: false,
        }
    }

    /// 清空缓冲并将单个值序列化为受限 MessagePack 切片。
    pub(crate) fn encode_into<T: Serialize>(&mut self, value: &T) -> Result<&[u8], RedisError> {
        self.bytes.clear();
        self.exceeded = false;
        value
            .serialize(&mut MessagePackSerializer::new(&mut *self))
            .map_err(|_| {
                if self.exceeded {
                    RedisError::ValueTooLarge { limit: self.limit }
                } else {
                    RedisError::Serialize
                }
            })?;
        Ok(&self.bytes)
    }

    /// 取出内部已编码字节缓冲，供单值编码直接移交所有权。
    fn into_inner(self) -> Vec<u8> {
        self.bytes
    }
}

impl std::io::Write for LimitedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            self.exceeded = true;
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "serialization limit exceeded",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::{RedisError, decode, encode, raw};

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    enum Kind {
        Fixture,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Payload {
        kind: Kind,
        name: String,
        values: Vec<u16>,
        bytes: Vec<u8>,
    }

    #[test]
    fn messagepack_round_trips_nested_values_and_option() {
        let payload = Payload {
            kind: Kind::Fixture,
            name: "fixture".to_owned(),
            values: vec![1, 2, 3],
            bytes: vec![0, 1, 255],
        };
        let encoded = encode(&Some(payload), 1024).expect("encode");
        let decoded: Option<Payload> = decode(&encoded, 1024).expect("decode");
        let decoded = decoded.expect("payload should be present");
        assert_eq!(decoded.kind, Kind::Fixture);
        assert_eq!(decoded.name, "fixture");
        assert_eq!(decoded.bytes, vec![0, 1, 255]);

        let encoded_none = encode(&Option::<Payload>::None, 8).expect("encode nil");
        assert_eq!(decode::<Option<Payload>>(&encoded_none, 8), Ok(None));
    }

    #[test]
    fn serialization_and_raw_values_are_bounded() {
        let error = encode(&"too long", 1).expect_err("limit should reject value");
        assert_eq!(error, RedisError::ValueTooLarge { limit: 1 });
        assert_eq!(raw(&[1u8, 2], 2).expect("raw"), &[1, 2]);
        assert_eq!(
            raw(&[1u8, 2], 1),
            Err(RedisError::ValueTooLarge { limit: 1 })
        );
    }

    #[test]
    fn malformed_messagepack_is_deserialize_error() {
        assert_eq!(decode::<u8>(&[0xc1], 8), Err(RedisError::Deserialize));
    }
}
