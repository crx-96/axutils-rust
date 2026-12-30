//! Redis 端点 URL 解析、凭据零化拆分、集群一致性校验与预算边界检查。

use std::time::Duration;

use axutils_core::secret::{ZeroizeOnDrop, Zeroizing};
#[cfg(feature = "cluster")]
use redis::cluster::ClusterClient;
use redis::{ConnectionInfo, RedisConnectionInfo};

use crate::error::RedisError;

/// 单个节点 URL 允许的最大字节数。
const MAX_ENDPOINT_BYTES: usize = 4 * 1024;
/// Cluster 引导节点允许的最大数量。
#[cfg(feature = "cluster")]
const MAX_CLUSTER_NODES: usize = 16;
/// 允许配置的最小超时时长。
const MIN_TIMEOUT: Duration = Duration::from_millis(1);
/// 允许配置的最大连接/读写超时时长。
const MAX_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// 允许配置的最大空闲/生命周期淘汰时长（24 小时）。
const MAX_POOL_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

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

/// 解析并校验单机端点 URL，输入串即时装入 `Zeroizing` 以防明文凭据滞留堆内存。
pub(super) fn parse_single_endpoint(url: String) -> Result<EndpointSpec, RedisError> {
    let url = Zeroizing::new(url);
    validate_endpoint(url.as_str())?;
    validate_database(url.as_str(), false)?;
    EndpointSpec::parse(url.as_str(), "url")
}

/// 解析并校验 Cluster 引导节点集合：检查数量上限、db=0、全节点凭据一致与上游构造合法性。
#[cfg(feature = "cluster")]
pub(super) fn parse_cluster_endpoints<I, S>(nodes: I) -> Result<Vec<EndpointSpec>, RedisError>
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

    Ok(parsed_nodes)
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
pub(super) fn bounded(
    value: usize,
    min: usize,
    max: usize,
    field: &'static str,
) -> Result<usize, RedisError> {
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(RedisError::invalid_config(field))
    }
}

/// 校验常规连接/响应超时是否落在 `[1 ms, 5 min]` 内。
pub(super) fn checked_timeout(
    value: Duration,
    field: &'static str,
) -> Result<Duration, RedisError> {
    if (MIN_TIMEOUT..=MAX_TIMEOUT).contains(&value) {
        Ok(value)
    } else {
        Err(RedisError::invalid_config(field))
    }
}

/// 校验连接池空闲/寿命淘汰时限是否落在 `[1 ms, 24 h]` 内。
pub(super) fn checked_lifetime(
    value: Duration,
    field: &'static str,
) -> Result<Duration, RedisError> {
    if (MIN_TIMEOUT..=MAX_POOL_LIFETIME).contains(&value) {
        Ok(value)
    } else {
        Err(RedisError::invalid_config(field))
    }
}
