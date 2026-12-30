//! 同步客户端的单机/集群连接工厂、池后端装配与单条命令池化执行。

use std::time::Duration;

#[cfg(feature = "cluster")]
use redis::cluster::{ClusterClient, ClusterConnection};
use redis::{Client as UpstreamClient, Cmd, Connection, ConnectionLike, FromRedisValue};

use super::RedisClient;
use crate::{
    config::{RedisConfig, RedisLimits, RedisMode},
    error::RedisError,
    pool::{ConnectionFactory, SyncPool},
    telemetry,
};

/// 单机同步连接工厂（仅在池互斥锁外部建连，并直接返回强类型 [`RedisError`]）。
pub(super) struct SingleFactory {
    /// 上游单机客户端配置。
    client: UpstreamClient,
    /// 建立 TCP 与认证握手的时间预算。
    connection_timeout: Duration,
    /// 单次读写响应的时间预算。
    response_timeout: Duration,
}

impl ConnectionFactory for SingleFactory {
    type Connection = Connection;

    fn connect(&self) -> Result<Self::Connection, RedisError> {
        let connection = self
            .client
            .get_connection_with_timeout(self.connection_timeout)
            .map_err(|error| RedisError::from_upstream(&error))?;
        connection
            .set_read_timeout(Some(self.response_timeout))
            .map_err(|error| RedisError::from_upstream(&error))?;
        connection
            .set_write_timeout(Some(self.response_timeout))
            .map_err(|error| RedisError::from_upstream(&error))?;
        Ok(connection)
    }
}

/// 集群同步连接工厂（复用构造阶段已绑定连接与响应超时的上游 [`ClusterClient`]）。
#[cfg(feature = "cluster")]
pub(super) struct ClusterFactory {
    /// 已绑定引导节点与超时预算的上游集群客户端。
    client: ClusterClient,
}

#[cfg(feature = "cluster")]
impl ConnectionFactory for ClusterFactory {
    type Connection = ClusterConnection;

    fn connect(&self) -> Result<Self::Connection, RedisError> {
        self.client
            .get_connection()
            .map_err(|error| RedisError::from_upstream(&error))
    }
}

/// 集群同步连接池组（常规命令池与非幂等写脚本专用零重发池隔离）。
#[cfg(feature = "cluster")]
pub(super) struct SyncClusterBackend {
    /// 常规命令与只读脚本连接池。
    pool: SyncPool<ClusterFactory>,
    /// 非幂等写脚本（`EVAL`）专用零重发连接池（`retries(0)`）。
    no_retry_pool: SyncPool<ClusterFactory>,
}

/// 同步后端拓扑枚举：构造期确定，执行期不隐式切换。
pub(super) enum SyncBackend {
    /// 单机同步连接池（装箱以与集群变体保持等宽）。
    Single(Box<SyncPool<SingleFactory>>),
    /// 集群同步连接池（装箱以消除变体体积差）。
    #[cfg(feature = "cluster")]
    Cluster(Box<SyncClusterBackend>),
}

/// 同步客户端共享内部状态（不含原始凭据副本，仅保存脱敏预算与连接池）。
pub(super) struct RedisClientInner {
    /// 不可变运行预算与拓扑摘要。
    pub(super) limits: RedisLimits,
    /// 同步连接池后端。
    pub(super) backend: SyncBackend,
}

/// 按已校验配置构建单机或集群同步连接池后端（惰性建连，零后台线程）。
pub(super) fn build_backend(config: &RedisConfig) -> Result<SyncBackend, RedisError> {
    let limits = config.limits;
    match &config.mode {
        RedisMode::Single(endpoint) => {
            let client = UpstreamClient::open(endpoint.to_connection_info())
                .map_err(|_| RedisError::invalid_config("url"))?;
            let factory = SingleFactory {
                client,
                connection_timeout: limits.connection_timeout,
                response_timeout: limits.response_timeout,
            };
            Ok(SyncBackend::Single(Box::new(SyncPool::new(
                factory,
                limits.pool_size,
                limits.pool_checkout_timeout,
                limits.idle_timeout,
                limits.max_lifetime,
            ))))
        }
        #[cfg(feature = "cluster")]
        RedisMode::Cluster(nodes) => {
            let infos: Vec<_> = nodes.iter().map(|node| node.to_connection_info()).collect();
            let client = ClusterClient::builder(infos.clone())
                .connection_timeout(limits.connection_timeout)
                .response_timeout(limits.response_timeout)
                .build()
                .map_err(|_| RedisError::invalid_config("nodes"))?;
            let no_retry_client = ClusterClient::builder(infos)
                .connection_timeout(limits.connection_timeout)
                .response_timeout(limits.response_timeout)
                .retries(0)
                .build()
                .map_err(|_| RedisError::invalid_config("nodes"))?;
            Ok(SyncBackend::Cluster(Box::new(SyncClusterBackend {
                pool: SyncPool::new(
                    ClusterFactory { client },
                    limits.pool_size,
                    limits.pool_checkout_timeout,
                    limits.idle_timeout,
                    limits.max_lifetime,
                ),
                no_retry_pool: SyncPool::new(
                    ClusterFactory {
                        client: no_retry_client,
                    },
                    limits.pool_size,
                    limits.pool_checkout_timeout,
                    limits.idle_timeout,
                    limits.max_lifetime,
                ),
            })))
        }
    }
}

impl RedisClient {
    /// 按指定重试策略从同步池借出连接执行单条命令，并记录脱敏观测事件。
    pub(super) fn execute_sync_with_retry<T: FromRedisValue>(
        &self,
        command: &Cmd,
        allow_transport_retry: bool,
    ) -> Result<T, RedisError> {
        let started = telemetry::start_timer();
        let mut connection_discarded = false;
        let backend_label = if self.inner.limits.is_cluster {
            "cluster"
        } else {
            "single"
        };
        #[cfg(not(feature = "cluster"))]
        let _ = allow_transport_retry;
        let result = match &self.inner.backend {
            SyncBackend::Single(pool) => execute_pooled(pool, command, &mut connection_discarded),
            #[cfg(feature = "cluster")]
            SyncBackend::Cluster(cluster) => {
                let target_pool = if allow_transport_retry {
                    &cluster.pool
                } else {
                    &cluster.no_retry_pool
                };
                execute_pooled(target_pool, command, &mut connection_discarded)
            }
        };
        telemetry::record_command(
            "sync",
            backend_label,
            &result,
            connection_discarded,
            started,
        );
        result
    }
}

/// 从同步池借出连接并执行命令；当错误表明连接协议边界受损时立即标记淘汰。
fn execute_pooled<F, T>(
    pool: &SyncPool<F>,
    command: &Cmd,
    connection_discarded: &mut bool,
) -> Result<T, RedisError>
where
    F: ConnectionFactory,
    T: FromRedisValue,
{
    let mut connection = pool.checkout()?;
    match command.query(&mut *connection) {
        Ok(value) => Ok(value),
        Err(error) => {
            let mapped = RedisError::from_upstream(&error);
            if mapped.should_discard_connection(connection.is_open()) {
                connection.mark_broken();
                *connection_discarded = true;
            }
            Err(mapped)
        }
    }
}
