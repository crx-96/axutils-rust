//! Redis 有界 MessagePack 编解码。
//!
//! 编码阶段通过 [`LimitedWriter`] 在写入流中即时执行字节上限拦截，避免先分配超大缓冲；
//! 解码阶段在反序列化前检查单值字节上限，原始二进制透传则由 [`raw`] 执行零拷贝借用校验。

use std::io::{self, Write};

use rmp_serde::Serializer as MessagePackSerializer;
use serde::Serialize;
#[cfg(any(feature = "sync", feature = "async", test))]
use serde::de::DeserializeOwned;

use crate::error::RedisError;

/// 将值编码为受单值字节预算约束的 MessagePack 字节向量。
pub(crate) fn encode<T: Serialize>(value: &T, limit: usize) -> Result<Vec<u8>, RedisError> {
    let mut writer = LimitedWriter::new(limit);
    writer.encode_into(value)?;
    Ok(writer.into_inner())
}

/// 校验单值字节预算并将 MessagePack 字节解码为拥有型值。
#[cfg(any(feature = "sync", feature = "async"))]
pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8], limit: usize) -> Result<T, RedisError> {
    if bytes.len() > limit {
        return Err(RedisError::ValueTooLarge { limit });
    }
    decode_unchecked(bytes)
}

/// 将已通过单值字节预算校验的 MessagePack 字节解码为拥有型值。
#[cfg(any(feature = "sync", feature = "async", test))]
pub(crate) fn decode_unchecked<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, RedisError> {
    rmp_serde::from_slice(bytes).map_err(|_| RedisError::Deserialize)
}

/// 校验 raw 字节切片是否满足单值上限并返回原借用切片，避免无意义拷贝。
pub(crate) fn raw<T: AsRef<[u8]> + ?Sized>(bytes: &T, limit: usize) -> Result<&[u8], RedisError> {
    let bytes = bytes.as_ref();
    if bytes.len() > limit {
        return Err(RedisError::ValueTooLarge { limit });
    }
    Ok(bytes)
}

/// 带硬字节上限且可跨项复用的 MessagePack 写入缓冲。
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

impl Write for LimitedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            self.exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "serialization limit exceeded",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::{decode_unchecked, encode, raw};
    use crate::error::RedisError;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Payload {
        name: String,
        values: Vec<u16>,
    }

    #[test]
    fn round_trips_nested_payload_and_enforces_limits() {
        let payload = Payload {
            name: "fixture".to_owned(),
            values: vec![1, 2, 3],
        };
        let bytes = encode(&payload, 256).unwrap();
        let decoded: Payload = decode_unchecked(&bytes).unwrap();
        assert_eq!(decoded, payload);

        assert_eq!(
            encode(&"too-long", 2),
            Err(RedisError::ValueTooLarge { limit: 2 })
        );
        assert_eq!(raw(&[1_u8, 2], 2), Ok(&[1_u8, 2][..]));
        assert_eq!(
            raw(&[1_u8, 2], 1),
            Err(RedisError::ValueTooLarge { limit: 1 })
        );
        assert_eq!(
            decode_unchecked::<u8>(&[0xc1]),
            Err(RedisError::Deserialize)
        );
    }
}
