//! Redis 错误模型与全链路脱敏 [`axutils_core::error::ErrorMeta`] 实现。
//!
//! 所有错误变体仅承载固定字段名、稳定分类与本地预算上限，绝不保存或回显连接 URL、
//! 用户名、密码、key、field、值、服务端原始错误文本或第三方底层错误链。

mod mapping;

use std::{error::Error, fmt};

/// Redis 传输失败的稳定分类。
///
/// 该枚举不保存 Redis 服务端原始响应、连接地址、认证信息或命令参数，适合记录到应用
/// 日志并用于调用方的重试决策。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RedisTransportErrorKind {
    /// 建立连接失败。
    Connection,
    /// Redis 拒绝了认证信息。
    Authentication,
    /// 连接建立或命令响应超过了底层时间预算。
    Timeout,
    /// Redis 协议解析或协议状态错误。
    Protocol,
    /// Redis 服务端返回了命令错误。
    Server,
    /// 底层网络 I/O 失败。
    Network,
    /// 无法进一步分类的传输失败。
    Other,
}

impl RedisTransportErrorKind {
    /// 返回用于日志与指标的稳定蛇形分类标识。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Connection => "connection",
            Self::Authentication => "authentication",
            Self::Timeout => "timeout",
            Self::Protocol => "protocol",
            Self::Server => "server",
            Self::Network => "network",
            Self::Other => "other",
        }
    }
}

impl fmt::Display for RedisTransportErrorKind {
    /// 输出稳定的传输错误分类名称，不含任何服务端明文细节。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Redis 配置、参数、编解码、连接、事务或并发预算错误。
///
/// 错误只包含固定字段名、稳定分类和资源上限，不保存完整 URL、用户名、密码、key、field、
/// 值或第三方错误对象；因此 [`std::error::Error::source`] 恒返回 `None`。
/// 全局客户端槽位的未初始化或重复初始化状态由 [`axutils_core::cell::GlobalError`] 独立表达。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RedisError {
    /// 配置字段无效。
    InvalidConfig {
        /// 无效配置的固定字段分类，例如 `"url"`、`"scheme"`、`"nodes"`、`"credentials"`、
        /// `"database"`、`"pool_size"`、`"idle_timeout"`、`"max_lifetime"` 或 `"ttl"`；
        /// 不包含 URL、节点地址、用户名、密码或其他配置值。
        field: &'static str,
    },
    /// key 为空或超过当前配置上限。
    InvalidKey,
    /// Hash field 为空或超过当前配置上限。
    InvalidField,
    /// Lua 脚本为空。
    InvalidScript,
    /// 值、批量参数或事务编码超过限制；`limit` 的单位由具体操作决定。
    ValueTooLarge {
        /// 当前操作允许的输入或批量预算；单位由操作决定（字节数或批量项数），不包含业务数据。
        limit: usize,
    },
    /// 多项响应累计字节数超过限制。
    ResponseTooLarge {
        /// 响应累计大小上限（字节），仅表示本地预算，不包含响应内容。
        limit: usize,
    },
    /// 集合或列表返回项数超过限制。
    CollectionTooLarge {
        /// 集合或列表允许返回的最大项数，仅表示本地数量预算，不包含返回值。
        limit: usize,
    },
    /// MessagePack 序列化失败。
    Serialize,
    /// MessagePack 反序列化失败。
    Deserialize,
    /// Redis 命令或连接传输失败。
    Transport(RedisTransportErrorKind),
    /// 连接池不可用或获取连接失败。
    Pool,
    /// 本地连接池等待或预算操作超时。
    Timeout,
    /// 异步 API 必须在 Tokio runtime 上下文中调用。
    RuntimeRequired,
    /// MULTI/EXEC 事务未能可靠完成。
    TransactionFailed,
    /// 当前操作不适用于客户端拓扑模式，例如在 Cluster 上执行事务。
    UnsupportedMode,
    /// 集群多 key 命令跨越了多个 hash slot。
    CrossSlot,
}

impl RedisError {
    /// 构造配置字段错误，仅保留静态字段标识。
    pub(crate) const fn invalid_config(field: &'static str) -> Self {
        Self::InvalidConfig { field }
    }
}

impl fmt::Display for RedisError {
    /// 格式化脱敏后的错误描述，绝不输出端点、凭据、键名或负载原文。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig { field } => {
                write!(formatter, "invalid Redis configuration field: {field}")
            }
            Self::InvalidKey => formatter.write_str("invalid Redis key"),
            Self::InvalidField => formatter.write_str("invalid Redis hash field"),
            Self::InvalidScript => formatter.write_str("invalid Redis Lua script"),
            Self::ValueTooLarge { limit } => {
                write!(
                    formatter,
                    "Redis input exceeds limit {limit} (unit depends on operation)"
                )
            }
            Self::ResponseTooLarge { limit } => {
                write!(formatter, "Redis response exceeds limit {limit} bytes")
            }
            Self::CollectionTooLarge { limit } => {
                write!(formatter, "Redis collection exceeds limit {limit} items")
            }
            Self::Serialize => formatter.write_str("Redis value serialization failed"),
            Self::Deserialize => formatter.write_str("Redis value deserialization failed"),
            Self::Transport(kind) => write!(formatter, "Redis transport failed: {kind}"),
            Self::Pool => formatter.write_str("Redis connection pool is unavailable"),
            Self::Timeout => formatter.write_str("Redis local operation timed out"),
            Self::RuntimeRequired => {
                formatter.write_str("Redis async API requires a Tokio runtime")
            }
            Self::TransactionFailed => formatter.write_str("Redis transaction failed"),
            Self::UnsupportedMode => {
                formatter.write_str("Redis operation is unsupported in this mode")
            }
            Self::CrossSlot => formatter.write_str("Redis multi-key operation crosses hash slots"),
        }
    }
}

impl Error for RedisError {}
