//! 同步与异步客户端共用的 [`CommandSpec`] 命令规格层。
//!
//! 将 50 类 Redis 命令的本地输入校验、Cluster 同槽（hash slot）检查、RESP 装配、
//! 响应字节/集合数量预算校验与 MessagePack 反序列化全部沉淀为单一实现，
//! 由 `RedisClient` 与 `AsyncRedisClient` 通过 `run_spec` 共享执行。

mod batch;
mod collection;
mod hash;
mod hash_batch;
mod key_ops;
mod string;
mod validation;

use redis::{Cmd, FromRedisValue};

pub(crate) use self::{
    batch::{DeleteManySpec, MgetBytesSpec, MgetSpec, MsetBytesSpec, MsetSpec},
    collection::{KeyEncodedScalarSpec, LrangeSpec, SmembersSpec},
    hash::{
        HashFieldScalarSpec, HgetBytesSpec, HgetSpec, HgetallBytesSpec, HgetallSpec, HsetBytesSpec,
        HsetSpec,
    },
    hash_batch::{HmgetBytesSpec, HmgetSpec, HsetManyBytesSpec, HsetManySpec},
    key_ops::{KeyExpireSpec, KeyIntSpec, KeyScalarSpec, PingSpec},
    string::{
        KeyGetBytesSpec, KeyGetEncodedSpec, LockAcquireSpec, SetBytesNxSpec, SetBytesSpec,
        SetEncodedSpec, SetNxEncodedSpec,
    },
    validation::{HashEntries, add_batch_bytes, add_response_bytes, check_key_slots, validate_key},
};
use crate::{config::RedisLimits, error::RedisError};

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
