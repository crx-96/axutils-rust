//! 已校验的 Redis 单机/集群配置与凭据零化封装。
//!
//! 凭据密码通过 [`Zeroizing<String>`] 保存，在 [`RedisConfig`] 析构时自动擦除堆内存；
//! 所有 `Debug` 输出统一脱敏，绝不打印连接端点、用户名或密码。

use std::{fmt, time::Duration};

use axutils_core::secret::{ZeroizeOnDrop, Zeroizing};
#[cfg(feature = "cluster")]
use redis::cluster::ClusterClient;
use redis::{ConnectionInfo, RedisConnectionInfo};

use crate::error::RedisError;

/// 单个节点 URL 允许的最大字节数。
pub(crate) const MAX_ENDPOINT_BYTES: usize = 4 * 1024;
/// Cluster 引导节点允许的最大数量。
#[cfg(feature = "cluster")]
pub(crate) const MAX_CLUSTER_NODES: usize = 16;
/// 单个 key 或 Hash field 的默认（同时也是最大）字节上限（16 KiB）。
pub(crate) const DEFAULT_MAX_KEY_BYTES: usize = 16 * 1024;
/// 单值默认字节上限（16 MiB）。
pub(crate) const DEFAULT_MAX_VALUE_BYTES: usize = 16 * 1024 * 1024;
/// 单值允许配置的最大字节上限（64 MiB）。
pub(crate) const MAX_VALUE_BYTES: usize = 64 * 1024 * 1024;
/// 批量操作默认最大项数。
pub(crate) const DEFAULT_MAX_BATCH_ITEMS: usize = 1_024;
/// 批量操作允许配置的最大项数。
pub(crate) const MAX_BATCH_ITEMS: usize = 16_384;
/// 批量参数默认累计字节上限（64 MiB）。
pub(crate) const DEFAULT_MAX_BATCH_BYTES: usize = 64 * 1024 * 1024;
/// 批量参数允许配置的最大累计字节上限（256 MiB）。
pub(crate) const MAX_BATCH_BYTES: usize = 256 * 1024 * 1024;
/// 多项响应默认累计字节上限（64 MiB）。
pub(crate) const DEFAULT_MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
/// 多项响应允许配置的最大累计字节上限（256 MiB）。
pub(crate) const MAX_RESPONSE_BYTES: usize = 256 * 1024 * 1024;
/// 集合读取默认最大项数。
pub(crate) const DEFAULT_MAX_COLLECTION_ITEMS: usize = 4_096;
/// 集合读取允许配置的最大项数。
pub(crate) const MAX_COLLECTION_ITEMS: usize = 65_536;
/// 单个事务默认最大排队命令数。
pub(crate) const DEFAULT_MAX_TRANSACTION_COMMANDS: usize = 128;
/// 单个事务允许配置的最大排队命令数。
pub(crate) const MAX_TRANSACTION_COMMANDS: usize = 1_024;
/// 单个事务默认最大 RESP 编码字节数（64 MiB）。
pub(crate) const DEFAULT_MAX_TRANSACTION_BYTES: usize = 64 * 1024 * 1024;
/// 单个事务允许配置的最大 RESP 编码字节数（256 MiB）。
pub(crate) const MAX_TRANSACTION_BYTES: usize = 256 * 1024 * 1024;
/// 连接池默认最大连接数（同步池与异步并发事务池共用）。
pub(crate) const DEFAULT_POOL_SIZE: usize = 8;
/// 连接池允许配置的最大连接数。
pub(crate) const MAX_POOL_SIZE: usize = 64;
/// 建立网络连接的默认时间预算。
pub(crate) const DEFAULT_CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);
/// 连接池 checkout / 事务并发槽位获取的默认等待预算。
pub(crate) const DEFAULT_POOL_CHECKOUT_TIMEOUT: Duration = Duration::from_secs(5);
/// Redis 命令响应的默认时间预算。
pub(crate) const DEFAULT_RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
/// 同步连接池默认的空闲连接淘汰时限（10 分钟）。
pub(crate) const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// 同步连接池默认的单连接最大生命周期（30 分钟）。
pub(crate) const DEFAULT_MAX_LIFETIME: Duration = Duration::from_secs(30 * 60);
/// 允许配置的最小超时时长。
pub(crate) const MIN_TIMEOUT: Duration = Duration::from_millis(1);
/// 允许配置的最大连接/读写超时时长。
pub(crate) const MAX_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// 允许配置的最大空闲/生命周期淘汰时长（24 小时）。
pub(crate) const MAX_POOL_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
/// 异步 `ConnectionManager` 默认断线重连次数。
#[cfg(feature = "async")]
pub(crate) const ASYNC_RECONNECT_RETRIES: usize = 6;
/// 异步 `ConnectionManager` 默认重连退避上限。
#[cfg(feature = "async")]
pub(crate) const ASYNC_RECONNECT_MAX_DELAY: Duration = Duration::from_secs(5);

/// 将解析后的连接信息与受 `Zeroizing<String>` 保护的密码分离存储的端点规格。
///
/// 底层 `sanitized` 不携带明文密码；密码仅以 `Zeroizing<String>` 形式保存，
/// 析构时由 [`ZeroizeOnDrop`] 保障自动清零。
#[derive(Clone)]
#[cfg_attr(not(any(feature = "sync", feature = "async")), allow(dead_code))]
pub(crate) struct EndpointSpec {
    /// 剥离密码后的已校验连接信息（含地址、TCP 选项、库号、用户名与协议设置）。
    sanitized: ConnectionInfo,
    /// 受析构清零保护的可选认证密码。
    password: Option<Zeroizing<String>>,
}

impl ZeroizeOnDrop for EndpointSpec {}

impl EndpointSpec {
    /// 从已通过前置校验的 URL 字符串解析并拆分密码至 `Zeroizing<String>`。
    fn parse(url: &str, field: &'static str) -> Result<Self, RedisError> {
        let parsed: ConnectionInfo = url.parse().map_err(|_| RedisError::invalid_config(field))?;
        let settings = parsed.redis_settings();
        let password = settings
            .password()
            .map(|secret| Zeroizing::new(secret.to_owned()));

        // 重建不含密码的 ConnectionInfo，避免密码以未受零化保护的 ArcStr 滞留。
        let mut clean_settings = RedisConnectionInfo::default()
            .set_db(settings.db())
            .set_protocol(settings.protocol());
        if let Some(username) = settings.username() {
            clean_settings = clean_settings.set_username(username);
        }
        if settings.skip_set_lib_name() {
            clean_settings = clean_settings.set_skip_set_lib_name();
        } else if let (Some(lib_name), Some(lib_ver)) = (settings.lib_name(), settings.lib_ver()) {
            clean_settings = clean_settings.set_lib_name(lib_name, lib_ver);
        }

        let sanitized = parsed.set_redis_settings(clean_settings);
        Ok(Self {
            sanitized,
            password,
        })
    }

    /// 供集群多节点凭据一致性校验读取用户名切片。
    #[cfg(feature = "cluster")]
    fn username(&self) -> Option<&str> {
        self.sanitized.redis_settings().username()
    }

    /// 供集群多节点凭据一致性校验读取密码切片。
    #[cfg(feature = "cluster")]
    fn password(&self) -> Option<&str> {
        self.password.as_deref().map(String::as_str)
    }

    /// 仅在构建上游驱动客户端的一瞬间重新装配完整 `ConnectionInfo`。
    #[cfg(any(feature = "sync", feature = "async", feature = "cluster"))]
    pub(crate) fn to_connection_info(&self) -> ConnectionInfo {
        let mut settings = self.sanitized.redis_settings().clone();
        if let Some(password) = &self.password {
            settings = settings.set_password(password.as_str());
        }
        self.sanitized.clone().set_redis_settings(settings)
    }
}

/// 经过校验的连接拓扑；所有密码字段均受 `Zeroizing<String>` 保护。
#[derive(Clone)]
#[cfg_attr(not(any(feature = "sync", feature = "async")), allow(dead_code))]
pub(crate) enum RedisMode {
    /// 单机拓扑端点。
    Single(EndpointSpec),
    /// Cluster 引导节点列表；保证非空、认证一致且均选择数据库 0。
    #[cfg(feature = "cluster")]
    #[cfg_attr(
        not(any(feature = "sync", feature = "cluster-async")),
        allow(dead_code)
    )]
    Cluster(Vec<EndpointSpec>),
}

impl ZeroizeOnDrop for RedisMode {}

/// 不含任何端点或凭据的不可变运行预算与拓扑摘要，供客户端实例长期持有与安全 `Debug` 输出。
#[derive(Clone, Copy)]
pub(crate) struct RedisLimits {
    /// 是否处于 Cluster 拓扑模式。
    pub(crate) is_cluster: bool,
    /// 已配置端点数量（仅供脱敏诊断展示）。
    pub(crate) endpoint_count: usize,
    /// 连接池最大连接数（同步池与异步并发事务池上限），范围 `1..=64`。
    pub(crate) pool_size: usize,
    /// 建立网络连接的时间预算。
    pub(crate) connection_timeout: Duration,
    /// 连接池 checkout 或异步事务并发槽位获取的等待预算。
    pub(crate) pool_checkout_timeout: Duration,
    /// Redis 命令响应的时间预算。
    pub(crate) response_timeout: Duration,
    /// 同步连接池空闲连接淘汰时限；`None` 表示不按空闲时长淘汰。
    pub(crate) idle_timeout: Option<Duration>,
    /// 同步连接池单连接最大生命周期；`None` 表示不按总存活时长淘汰。
    pub(crate) max_lifetime: Option<Duration>,
    /// 单个 key 或 Hash field 的字节上限。
    pub(crate) max_key_bytes: usize,
    /// 单值原始或 MessagePack 编码字节上限。
    pub(crate) max_value_bytes: usize,
    /// 批量 key/field 操作的项数上限。
    pub(crate) max_batch_items: usize,
    /// 批量参数累计字节预算（不含 RESP 帧头开销）。
    pub(crate) max_batch_bytes: usize,
    /// 多项响应有效载荷的累计字节上限。
    pub(crate) max_response_bytes: usize,
    /// 集合或列表读取的最大项数。
    pub(crate) max_collection_items: usize,
    /// 单个事务最多排队的命令数。
    pub(crate) max_transaction_commands: usize,
    /// 事务中排队命令的 RESP 编码累计字节预算。
    pub(crate) max_transaction_bytes: usize,
}

impl RedisLimits {
    /// 按给定拓扑摘要构造全部默认预算。
    const fn defaults(is_cluster: bool, endpoint_count: usize) -> Self {
        Self {
            is_cluster,
            endpoint_count,
            pool_size: DEFAULT_POOL_SIZE,
            connection_timeout: DEFAULT_CONNECTION_TIMEOUT,
            pool_checkout_timeout: DEFAULT_POOL_CHECKOUT_TIMEOUT,
            response_timeout: DEFAULT_RESPONSE_TIMEOUT,
            idle_timeout: Some(DEFAULT_IDLE_TIMEOUT),
            max_lifetime: Some(DEFAULT_MAX_LIFETIME),
            max_key_bytes: DEFAULT_MAX_KEY_BYTES,
            max_value_bytes: DEFAULT_MAX_VALUE_BYTES,
            max_batch_items: DEFAULT_MAX_BATCH_ITEMS,
            max_batch_bytes: DEFAULT_MAX_BATCH_BYTES,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            max_collection_items: DEFAULT_MAX_COLLECTION_ITEMS,
            max_transaction_commands: DEFAULT_MAX_TRANSACTION_COMMANDS,
            max_transaction_bytes: DEFAULT_MAX_TRANSACTION_BYTES,
        }
    }
}

impl fmt::Debug for RedisLimits {
    /// 以完全脱敏的字段视图输出拓扑与预算参数，不包含任何地址或凭据。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RedisConfig")
            .field(
                "mode",
                if self.is_cluster {
                    &"cluster"
                } else {
                    &"single"
                },
            )
            .field("endpoint_count", &self.endpoint_count)
            .field("endpoints", &"[REDACTED]")
            .field("pool_size", &self.pool_size)
            .field("connection_timeout", &self.connection_timeout)
            .field("pool_checkout_timeout", &self.pool_checkout_timeout)
            .field("response_timeout", &self.response_timeout)
            .field("idle_timeout", &self.idle_timeout)
            .field("max_lifetime", &self.max_lifetime)
            .field("max_key_bytes", &self.max_key_bytes)
            .field("max_value_bytes", &self.max_value_bytes)
            .field("max_batch_items", &self.max_batch_items)
            .field("max_batch_bytes", &self.max_batch_bytes)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("max_collection_items", &self.max_collection_items)
            .field("max_transaction_commands", &self.max_transaction_commands)
            .field("max_transaction_bytes", &self.max_transaction_bytes)
            .finish()
    }
}

/// 已校验的 Redis 单机或 Cluster 配置。
///
/// [`RedisConfig::single`] 与（启用 `cluster` feature 时提供的）`RedisConfig::cluster`
/// 仅执行本地 URL、数据库号与凭据一致性校验，不会发起网络连接。
/// 认证密码以 `Zeroizing<String>` 存储并在配置析构时自动清零（实现 [`ZeroizeOnDrop`]）；
/// 字段和凭据不通过 getter 暴露，`Debug` 恒输出 `[REDACTED]`。
#[derive(Clone)]
pub struct RedisConfig {
    /// 已校验的单机或集群拓扑及受零化保护的密码。
    #[cfg_attr(not(any(feature = "sync", feature = "async")), allow(dead_code))]
    pub(crate) mode: RedisMode,
    /// 不含凭据的运行预算与拓扑摘要。
    pub(crate) limits: RedisLimits,
}

impl ZeroizeOnDrop for RedisConfig {}

impl fmt::Debug for RedisConfig {
    /// 复用脱敏预算视图，绝不输出端点、用户名或密码。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.limits, formatter)
    }
}

impl RedisConfig {
    /// 创建并校验单机 Redis 配置。
    ///
    /// 仅接受 `redis://` 协议且不包含控制字符；不建立网络连接。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_redis::RedisConfig;
    ///
    /// let config = RedisConfig::single("redis://127.0.0.1:6379/0").unwrap();
    /// assert!(format!("{config:?}").contains("[REDACTED]"));
    /// ```
    pub fn single(url: impl Into<String>) -> Result<Self, RedisError> {
        let url = Zeroizing::new(url.into());
        validate_endpoint(url.as_str())?;
        validate_database(url.as_str(), false)?;
        let spec = EndpointSpec::parse(url.as_str(), "url")?;
        Ok(Self {
            mode: RedisMode::Single(spec),
            limits: RedisLimits::defaults(false, 1),
        })
    }

    /// 创建并校验 Redis Cluster 初始引导节点配置。
    ///
    /// 最多接受 16 个引导节点；所有节点必须使用 `redis://` 与数据库 `0`，
    /// 且驱动解码后的用户名和密码须在全部节点保持一致（或均缺失）。不建立网络连接。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_redis::RedisConfig;
    ///
    /// let config = RedisConfig::cluster([
    ///     "redis://127.0.0.1:7000/0",
    ///     "redis://127.0.0.1:7001/0",
    /// ]).unwrap();
    /// assert!(format!("{config:?}").contains("cluster"));
    /// ```
    #[cfg(feature = "cluster")]
    #[cfg_attr(docsrs, doc(cfg(feature = "cluster")))]
    pub fn cluster<I, S>(nodes: I) -> Result<Self, RedisError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut parsed_nodes: Vec<EndpointSpec> = Vec::new();
        for node in nodes {
            if parsed_nodes.len() >= MAX_CLUSTER_NODES {
                return Err(RedisError::invalid_config("nodes"));
            }
            let node = Zeroizing::new(node.into());
            validate_endpoint(node.as_str())?;
            validate_database(node.as_str(), true)?;
            let spec = EndpointSpec::parse(node.as_str(), "nodes")?;
            if let Some(first) = parsed_nodes.first()
                && (first.username() != spec.username() || first.password() != spec.password())
            {
                return Err(RedisError::invalid_config("credentials"));
            }
            parsed_nodes.push(spec);
        }
        if parsed_nodes.is_empty() {
            return Err(RedisError::invalid_config("nodes"));
        }

        // 用同一批节点信息交由上游验证其余集群配置合法性，不发起连接。
        let infos: Vec<ConnectionInfo> = parsed_nodes
            .iter()
            .map(EndpointSpec::to_connection_info)
            .collect();
        ClusterClient::builder(infos)
            .build()
            .map_err(|_| RedisError::invalid_config("nodes"))?;

        let count = parsed_nodes.len();
        Ok(Self {
            mode: RedisMode::Cluster(parsed_nodes),
            limits: RedisLimits::defaults(true, count),
        })
    }

    /// 设置连接池最大连接数（同步连接池与异步并发事务池共用），范围为 `1..=64`。
    pub fn with_pool_size(mut self, max: usize) -> Result<Self, RedisError> {
        self.limits.pool_size = bounded(max, 1, MAX_POOL_SIZE, "pool_size")?;
        Ok(self)
    }

    /// 设置建立网络连接的时间预算，范围为 `1 ms..=5 min`。
    pub fn with_connection_timeout(mut self, timeout: Duration) -> Result<Self, RedisError> {
        self.limits.connection_timeout = checked_timeout(timeout, "connection_timeout")?;
        Ok(self)
    }

    /// 设置同步连接池 checkout 及异步事务并发槽位获取的等待预算，范围为 `1 ms..=5 min`。
    pub fn with_pool_checkout_timeout(mut self, timeout: Duration) -> Result<Self, RedisError> {
        self.limits.pool_checkout_timeout = checked_timeout(timeout, "pool_checkout_timeout")?;
        Ok(self)
    }

    /// 设置 Redis 命令响应时间预算，范围为 `1 ms..=5 min`。
    pub fn with_response_timeout(mut self, timeout: Duration) -> Result<Self, RedisError> {
        self.limits.response_timeout = checked_timeout(timeout, "response_timeout")?;
        Ok(self)
    }

    /// 设置同步连接池空闲连接惰性淘汰时限；`Some` 时范围为 `1 ms..=24 h`，`None` 表示关闭空闲淘汰。
    pub fn with_idle_timeout(mut self, timeout: Option<Duration>) -> Result<Self, RedisError> {
        self.limits.idle_timeout = timeout
            .map(|value| checked_lifetime(value, "idle_timeout"))
            .transpose()?;
        Ok(self)
    }

    /// 设置同步连接池单连接最大存活时间；`Some` 时范围为 `1 ms..=24 h`，`None` 表示关闭寿命淘汰。
    pub fn with_max_lifetime(mut self, lifetime: Option<Duration>) -> Result<Self, RedisError> {
        self.limits.max_lifetime = lifetime
            .map(|value| checked_lifetime(value, "max_lifetime"))
            .transpose()?;
        Ok(self)
    }

    /// 设置 key 与 Hash field 的最大字节数，范围为 `1..=16 KiB`。
    pub fn with_max_key_bytes(mut self, limit: usize) -> Result<Self, RedisError> {
        self.limits.max_key_bytes = bounded(limit, 1, DEFAULT_MAX_KEY_BYTES, "max_key_bytes")?;
        Ok(self)
    }

    /// 设置单值最大原始或 MessagePack 编码字节数，范围为 `1..=64 MiB`。
    pub fn with_max_value_bytes(mut self, limit: usize) -> Result<Self, RedisError> {
        self.limits.max_value_bytes = bounded(limit, 1, MAX_VALUE_BYTES, "max_value_bytes")?;
        Ok(self)
    }

    /// 设置批量 key/field 的最大项数，范围为 `1..=16,384`。
    pub fn with_max_batch_items(mut self, limit: usize) -> Result<Self, RedisError> {
        self.limits.max_batch_items = bounded(limit, 1, MAX_BATCH_ITEMS, "max_batch_items")?;
        Ok(self)
    }

    /// 设置批量命令参数累计字节上限，范围为 `1..=256 MiB`。
    pub fn with_max_batch_bytes(mut self, limit: usize) -> Result<Self, RedisError> {
        self.limits.max_batch_bytes = bounded(limit, 1, MAX_BATCH_BYTES, "max_batch_bytes")?;
        Ok(self)
    }

    /// 设置多项响应累计字节上限，范围为 `1..=256 MiB`。
    pub fn with_max_response_bytes(mut self, limit: usize) -> Result<Self, RedisError> {
        self.limits.max_response_bytes =
            bounded(limit, 1, MAX_RESPONSE_BYTES, "max_response_bytes")?;
        Ok(self)
    }

    /// 设置集合与列表读取的最大项数，范围为 `1..=65,536`。
    pub fn with_max_collection_items(mut self, limit: usize) -> Result<Self, RedisError> {
        self.limits.max_collection_items =
            bounded(limit, 1, MAX_COLLECTION_ITEMS, "max_collection_items")?;
        Ok(self)
    }

    /// 设置事务最大排队命令数，范围为 `1..=1,024`。
    pub fn with_max_transaction_commands(mut self, limit: usize) -> Result<Self, RedisError> {
        self.limits.max_transaction_commands = bounded(
            limit,
            1,
            MAX_TRANSACTION_COMMANDS,
            "max_transaction_commands",
        )?;
        Ok(self)
    }

    /// 设置事务排队命令的 RESP 编码总字节上限，范围为 `1..=256 MiB`。
    pub fn with_max_transaction_bytes(mut self, limit: usize) -> Result<Self, RedisError> {
        self.limits.max_transaction_bytes =
            bounded(limit, 1, MAX_TRANSACTION_BYTES, "max_transaction_bytes")?;
        Ok(self)
    }

    /// 返回当前配置是否处于 Cluster 拓扑模式。
    pub const fn is_cluster(&self) -> bool {
        self.limits.is_cluster
    }
}

/// 校验单个端点字符串的非空性、长度上限、控制字符与 `redis://` 协议头。
fn validate_endpoint(endpoint: &str) -> Result<(), RedisError> {
    if endpoint.is_empty()
        || endpoint.len() > MAX_ENDPOINT_BYTES
        || endpoint.chars().any(char::is_control)
    {
        return Err(RedisError::invalid_config("url"));
    }
    if !endpoint.starts_with("redis://") {
        return Err(RedisError::invalid_config("scheme"));
    }
    Ok(())
}

/// 校验 URL 路径中的数据库编号；单机要求非负整数，Cluster 要求只能为 0。
fn validate_database(endpoint: &str, cluster: bool) -> Result<(), RedisError> {
    let after_scheme = &endpoint["redis://".len()..];
    let Some(slash) = after_scheme.find('/') else {
        return Ok(());
    };
    let database = &after_scheme[slash + 1..];
    let database = database.split(['?', '#']).next().unwrap_or_default();
    if database.is_empty() {
        return Ok(());
    }
    let Ok(number) = database.parse::<i64>() else {
        return Err(RedisError::invalid_config("database"));
    };
    if number < 0 || (cluster && number != 0) {
        return Err(RedisError::invalid_config("database"));
    }
    Ok(())
}

/// 校验无符号整型配置值是否落在闭区间 `[min, max]` 内。
fn bounded(value: usize, min: usize, max: usize, field: &'static str) -> Result<usize, RedisError> {
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(RedisError::invalid_config(field))
    }
}

/// 校验常规连接/响应超时是否落在 `[1 ms, 5 min]` 内。
fn checked_timeout(value: Duration, field: &'static str) -> Result<Duration, RedisError> {
    if (MIN_TIMEOUT..=MAX_TIMEOUT).contains(&value) {
        Ok(value)
    } else {
        Err(RedisError::invalid_config(field))
    }
}

/// 校验连接池空闲/寿命淘汰时限是否落在 `[1 ms, 24 h]` 内。
fn checked_lifetime(value: Duration, field: &'static str) -> Result<Duration, RedisError> {
    if (MIN_TIMEOUT..=MAX_POOL_LIFETIME).contains(&value) {
        Ok(value)
    } else {
        Err(RedisError::invalid_config(field))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axutils_core::secret::ZeroizeOnDrop;

    use super::RedisConfig;
    use crate::error::RedisError;

    fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}

    #[test]
    fn config_implements_zeroize_on_drop_and_redacts_debug() {
        assert_zeroize_on_drop::<RedisConfig>();
        let config = RedisConfig::single("redis://alice:super-secret@127.0.0.1:6379/2")
            .unwrap()
            .with_idle_timeout(Some(Duration::from_secs(30)))
            .unwrap()
            .with_max_lifetime(None)
            .unwrap();
        let debug = format!("{config:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("alice"));
        assert!(!debug.contains("super-secret"));
        assert!(!debug.contains("127.0.0.1"));
        assert!(!config.is_cluster());
    }

    #[test]
    fn rejects_out_of_range_timeouts_lifetimes_and_urls() {
        assert_eq!(
            RedisConfig::single(""),
            Err(RedisError::InvalidConfig { field: "url" })
        );
        assert_eq!(
            RedisConfig::single("rediss://127.0.0.1:6379/0"),
            Err(RedisError::InvalidConfig { field: "scheme" })
        );
        assert_eq!(
            RedisConfig::single("redis://127.0.0.1:6379/-1"),
            Err(RedisError::InvalidConfig { field: "database" })
        );
        assert_eq!(
            RedisConfig::single("redis://127.0.0.1:6379/notanumber"),
            Err(RedisError::InvalidConfig { field: "database" })
        );

        let base = RedisConfig::single("redis://127.0.0.1:6379/0").unwrap();
        assert_eq!(
            base.clone().with_idle_timeout(Some(Duration::ZERO)),
            Err(RedisError::InvalidConfig {
                field: "idle_timeout"
            })
        );
        assert_eq!(
            base.clone().with_max_lifetime(Some(Duration::MAX)),
            Err(RedisError::InvalidConfig {
                field: "max_lifetime"
            })
        );
        assert_eq!(
            base.with_connection_timeout(Duration::ZERO),
            Err(RedisError::InvalidConfig {
                field: "connection_timeout"
            })
        );
    }

    impl PartialEq for RedisConfig {
        fn eq(&self, other: &Self) -> bool {
            self.limits.pool_size == other.limits.pool_size
        }
    }
}
