//! 共享客户端状态与惰性后端装配；同步连接管理由 pool 模块负责。

#[cfg(feature = "redis-async")]
use std::sync::OnceLock;
use std::{fmt, sync::Arc};

#[cfg(feature = "redis-cluster")]
use ::redis::cluster::ClusterClient;
#[cfg(feature = "redis-cluster-async")]
use ::redis::cluster_async::ClusterConnection as AsyncClusterConnection;
#[cfg(feature = "redis-async")]
use ::redis::{
    Client as UpstreamClient,
    aio::{ConnectionManager, MultiplexedConnection},
};
use r2d2::Pool;
#[cfg(feature = "redis-async")]
use tokio::sync::{Mutex as AsyncMutex, OnceCell};

use crate::redis::{RedisConfig, RedisError, config::RedisMode};

mod pool;
#[cfg(feature = "redis-async")]
pub(super) use pool::should_discard_multiplexed_transaction_connection;
#[cfg(feature = "redis-cluster")]
use pool::{ClusterManager, ClusterPool};
pub(super) use pool::{
    ManagedConnection, SyncManagerError, pool_error, should_discard_connection,
    should_discard_transaction_connection,
};
use pool::{SingleManager, SinglePool};

#[cfg(test)]
mod fake;
#[cfg(test)]
pub(crate) use fake::TestRedisBackend;

/// 可复用的 Redis 客户端实例。
///
/// 一个实例可以独立配置为单机或 Cluster；`Clone` 只共享同一个连接池和异步连接状态，不会
/// 复制认证信息或预热额外连接。构造阶段只做本地配置和 backend 初始化，不访问 Redis；首次
/// 命令才可能报告连接失败。同步方法会阻塞当前线程，不会把调用转移到线程池，也不会创建
/// Tokio runtime；底层 `r2d2` 连接池的内部管理 worker 仍由连接池自身维护。
pub struct RedisClient {
    /// 克隆共享的配置、同步池和异步连接槽；最后一个拥有者释放底层状态。
    pub(crate) inner: Arc<RedisClientInner>,
}

/// 一个 Redis 配置对应的共享状态；同步和异步连接分别拥有各自生命周期。
pub(crate) struct RedisClientInner {
    /// 本地校验后的不可变配置；只通过脱敏 Debug 对外展示。
    pub(crate) config: RedisConfig,
    /// 构造时建立但不预热连接的同步池。
    pub(super) sync: SyncBackend,
    /// 首次异步命令才在调用方 runtime 中初始化的连接槽。
    #[cfg(feature = "redis-async")]
    pub(super) async_backend: AsyncBackend,
}

/// 同步命令的具体连接池；选择由配置拓扑确定，不在命令失败时隐式切换。
pub(super) enum SyncBackend {
    /// 单机连接池。
    Single(SinglePool),
    /// 集群连接池，每条连接处理集群路由。
    #[cfg(feature = "redis-cluster")]
    Cluster(ClusterPool),
    #[cfg(test)]
    Fake(Arc<TestRedisBackend>),
}

/// 单机异步后端状态；单独装箱以压缩枚举体积，避免集群/未支持变体承担多余内存。
#[cfg(feature = "redis-async")]
pub(super) struct AsyncSingleBackend {
    /// 只保存本地连接配置的上游客户端。
    pub(super) client: UpstreamClient,
    /// 首连成功后缓存的只读快路径；常规命令免取异步互斥锁直接克隆，失败态绝不写入。
    pub(super) ready: OnceLock<ConnectionManager>,
    /// 普通命令共享当前轮的首连结果；新调用只替换已失败的一轮。
    pub(super) manager: AsyncMutex<Arc<OnceCell<Result<ConnectionManager, RedisError>>>>,
    /// 串行化异步事务并暂存上一笔可靠结束的事务连接；取出期间取消会丢弃连接。
    pub(super) transaction: AsyncMutex<Option<MultiplexedConnection>>,
}

/// 集群异步后端状态；单独装箱以压缩枚举体积，避免单机变体承担集群字段大小。
#[cfg(feature = "redis-cluster-async")]
pub(super) struct AsyncClusterBackend {
    /// 仅包含本地引导节点配置的上游客户端。
    pub(super) client: ClusterClient,
    /// 首次建连成功后缓存的只读快路径；常规命令免取异步互斥锁直接克隆，失败态绝不写入。
    pub(super) ready: OnceLock<AsyncClusterConnection>,
    /// 集群连接初始化槽；后续克隆共享上游路由状态。
    pub(super) connection: AsyncMutex<Option<AsyncClusterConnection>>,
}

/// 异步连接及初始化门闩；普通命令和事务不共享同一连接。
#[cfg(feature = "redis-async")]
pub(super) enum AsyncBackend {
    /// 单机普通命令使用可重连 manager，事务使用独立且串行借出的连接。
    Single(Box<AsyncSingleBackend>),
    /// 集群异步连接独立于同步池，并在首次命令时初始化。
    #[cfg(feature = "redis-cluster-async")]
    Cluster(Box<AsyncClusterBackend>),
    /// 只启用同步 Cluster 时保留此状态，异步命令返回 UnsupportedMode。
    #[cfg(all(feature = "redis-cluster", not(feature = "redis-cluster-async")))]
    UnsupportedCluster,
    #[cfg(test)]
    Fake(Arc<TestRedisBackend>),
}

impl Clone for RedisClient {
    /// 只增加共享状态的引用计数，不复制配置、不建立连接。
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl RedisClient {
    /// 根据已校验配置创建客户端。
    ///
    /// 此方法不建立网络连接；连接池采用惰性连接，异步 manager 也只在第一次异步命令时
    /// 在调用方 runtime 中创建。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils::redis::{RedisClient, RedisConfig};
    /// let client = RedisClient::new(RedisConfig::single("redis://127.0.0.1:6379/0").unwrap())
    ///     .unwrap();
    /// let _clone = client.clone();
    /// ```
    pub fn new(config: RedisConfig) -> Result<Self, RedisError> {
        // 单次拓扑匹配直接复用已解析连接配置，同步池 min_idle 为零、异步后端仅建空槽。
        let inner = match &config.mode {
            RedisMode::Single(client) => {
                let manager = SingleManager {
                    client: client.clone(),
                    connection_timeout: config.connection_timeout,
                    response_timeout: config.response_timeout,
                };
                let pool = Pool::builder()
                    .max_size(config.pool_size as u32)
                    .min_idle(Some(0))
                    .connection_timeout(config.pool_checkout_timeout)
                    .build(manager)
                    .map_err(|_| RedisError::Pool)?;
                let sync = SyncBackend::Single(pool);
                #[cfg(feature = "redis-async")]
                let async_backend = AsyncBackend::Single(Box::new(AsyncSingleBackend {
                    client: client.clone(),
                    ready: OnceLock::new(),
                    manager: AsyncMutex::default(),
                    transaction: AsyncMutex::new(None),
                }));
                RedisClientInner {
                    config,
                    sync,
                    #[cfg(feature = "redis-async")]
                    async_backend,
                }
            }
            #[cfg(feature = "redis-cluster")]
            RedisMode::Cluster(nodes) => {
                let client = ClusterClient::builder(nodes.clone())
                    .connection_timeout(config.connection_timeout)
                    .response_timeout(config.response_timeout)
                    .build()
                    .map_err(|_| RedisError::invalid_config("nodes"))?;
                #[cfg(feature = "redis-cluster-async")]
                let async_backend = AsyncBackend::Cluster(Box::new(AsyncClusterBackend {
                    client: client.clone(),
                    ready: OnceLock::new(),
                    connection: AsyncMutex::new(None),
                }));
                #[cfg(all(feature = "redis-async", not(feature = "redis-cluster-async")))]
                let async_backend = AsyncBackend::UnsupportedCluster;
                let manager = ClusterManager { client };
                let pool = Pool::builder()
                    .max_size(config.pool_size as u32)
                    .min_idle(Some(0))
                    .connection_timeout(config.pool_checkout_timeout)
                    .build(manager)
                    .map_err(|_| RedisError::Pool)?;
                RedisClientInner {
                    config,
                    sync: SyncBackend::Cluster(pool),
                    #[cfg(feature = "redis-async")]
                    async_backend,
                }
            }
        };

        // 两种执行方式共享同一份不可变预算和拓扑，所有克隆沿用此状态。
        Ok(Self {
            inner: Arc::new(inner),
        })
    }
}
impl fmt::Debug for RedisClient {
    /// 复用配置的脱敏表示，不打印上游 client 或连接对象。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RedisClient")
            .field("config", &self.inner.config)
            .finish()
    }
}
