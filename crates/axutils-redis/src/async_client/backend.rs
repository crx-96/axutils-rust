//! 异步客户端的单机/集群连接后端、锁外单飞握手槽与命令传输派发。

use std::{
    future::Future,
    sync::{Arc, OnceLock},
};

use redis::{
    Client as UpstreamClient, Cmd, FromRedisValue,
    aio::{ConnectionManager, ConnectionManagerConfig},
};
#[cfg(feature = "cluster-async")]
use redis::{cluster::ClusterClient, cluster_async::ClusterConnection as AsyncClusterConnection};
use tokio::{
    runtime::Handle as RuntimeHandle,
    sync::{Mutex as AsyncMutex, OnceCell},
};

use super::{AsyncRedisClient, tx_pool::AsyncTransactionPool};
use crate::{
    config::{
        ASYNC_RECONNECT_MAX_DELAY, ASYNC_RECONNECT_RETRIES, RedisConfig, RedisLimits, RedisMode,
    },
    error::RedisError,
    telemetry,
};

/// 锁外单飞连接槽：常规热路径零锁克隆，首连期通过 `Arc<OnceCell>` 共享握手且支持取消接手。
pub(super) struct SingleFlightSlot<C> {
    /// 首次握手成功后缓存的只读无锁快路径；失败结果绝不写入。
    ready: OnceLock<C>,
    /// 仅保护“轮次替换”的短临界区锁，绝不跨网络 `.await` 持有。
    attempt: AsyncMutex<Arc<OnceCell<Result<C, RedisError>>>>,
}

impl<C> Default for SingleFlightSlot<C> {
    fn default() -> Self {
        Self {
            ready: OnceLock::new(),
            attempt: AsyncMutex::new(Arc::new(OnceCell::new())),
        }
    }
}

impl<C: Clone> SingleFlightSlot<C> {
    /// 获取已就绪连接或在锁外执行单飞握手；失败轮次自动重置以允许后续调用重试。
    async fn get_or_connect<F, Fut>(&self, connect: F) -> Result<C, RedisError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<C, RedisError>>,
    {
        if let Some(conn) = self.ready.get() {
            return Ok(conn.clone());
        }

        // 仅在极短锁内决定沿用当前进行中轮次或替换已失败轮次，随后立即释放互斥锁。
        let attempt = {
            let mut current = self.attempt.lock().await;
            match current.get() {
                Some(Ok(conn)) => {
                    let _ = self.ready.set(conn.clone());
                    return Ok(conn.clone());
                }
                Some(Err(_)) => *current = Arc::new(OnceCell::new()),
                None => {}
            }
            Arc::clone(&current)
        };

        // 锁外由调用者驱动握手：Leader 被取消时 tokio::sync::OnceCell 会立即唤醒下一等待者接手。
        let result = attempt.get_or_init(connect).await.clone();
        if let Ok(conn) = &result {
            let _ = self.ready.set(conn.clone());
        }
        result
    }
}

/// 单机异步后端状态。
pub(super) struct AsyncSingleBackend {
    /// 仅包含连接参数的不可变上游客户端。
    pub(super) client: UpstreamClient,
    /// 普通命令使用的可重连 `ConnectionManager` 单飞槽。
    manager: SingleFlightSlot<ConnectionManager>,
    /// 非幂等写脚本（`EVAL`）专用的零自动重发 `ConnectionManager` 单飞槽（惰性建连）。
    no_retry_manager: SingleFlightSlot<ConnectionManager>,
    /// 与普通命令隔离的有界并发 `MULTI/EXEC` 事务连接池。
    pub(super) tx_pool: AsyncTransactionPool,
}

/// 集群异步后端状态（锁外 `OnceCell` 单飞握手，彻底消除持锁 `.await` 雪崩）。
#[cfg(feature = "cluster-async")]
pub(super) struct AsyncClusterBackend {
    /// 已绑定连接/响应超时的上游集群客户端（常规与只读命令使用）。
    client: ClusterClient,
    /// 非幂等写脚本（`EVAL`）专用的零重发集群客户端（`retries(0)`）。
    no_retry_client: ClusterClient,
    /// 异步集群连接单飞槽。
    connection: SingleFlightSlot<AsyncClusterConnection>,
    /// 非幂等写脚本专用的零重发异步集群连接单飞槽（惰性建连）。
    no_retry_connection: SingleFlightSlot<AsyncClusterConnection>,
}

/// 异步后端拓扑枚举。
pub(super) enum AsyncBackend {
    /// 单机异步后端。
    Single(Box<AsyncSingleBackend>),
    /// 异步 Cluster 后端。
    #[cfg(feature = "cluster-async")]
    Cluster(Box<AsyncClusterBackend>),
    /// 仅启用了同步 `cluster` 而未启用 `cluster-async` 时的受控拒绝状态。
    #[cfg(all(feature = "cluster", not(feature = "cluster-async")))]
    UnsupportedCluster,
}

/// 异步客户端共享内部状态（不含凭据副本，仅保存脱敏预算与异步后端）。
pub(super) struct AsyncRedisClientInner {
    /// 不可变运行预算与拓扑摘要。
    pub(super) limits: RedisLimits,
    /// 异步连接后端。
    pub(super) backend: AsyncBackend,
}

/// 按已校验配置构建单机或集群异步连接后端（惰性建连，不要求 runtime）。
pub(super) fn build_backend(config: &RedisConfig) -> Result<AsyncBackend, RedisError> {
    let limits = config.limits;
    match &config.mode {
        RedisMode::Single(endpoint) => {
            let client = UpstreamClient::open(endpoint.to_connection_info())
                .map_err(|_| RedisError::invalid_config("url"))?;
            Ok(AsyncBackend::Single(Box::new(AsyncSingleBackend {
                client,
                manager: SingleFlightSlot::default(),
                no_retry_manager: SingleFlightSlot::default(),
                tx_pool: AsyncTransactionPool::new(limits.pool_size),
            })))
        }
        #[cfg(feature = "cluster-async")]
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
            Ok(AsyncBackend::Cluster(Box::new(AsyncClusterBackend {
                client,
                no_retry_client,
                connection: SingleFlightSlot::default(),
                no_retry_connection: SingleFlightSlot::default(),
            })))
        }
        #[cfg(all(feature = "cluster", not(feature = "cluster-async")))]
        RedisMode::Cluster(_) => Ok(AsyncBackend::UnsupportedCluster),
    }
}

impl AsyncRedisClient {
    /// 在当前 Tokio runtime 上按重试策略执行单条已校验异步命令。
    pub(super) async fn execute_async_with_retry<T: FromRedisValue>(
        &self,
        command: &Cmd,
        allow_transport_retry: bool,
    ) -> Result<T, RedisError> {
        let started = telemetry::start_timer();
        let backend_label = if self.inner.limits.is_cluster {
            "cluster"
        } else {
            "single"
        };
        let result = if RuntimeHandle::try_current().is_err() {
            Err(RedisError::RuntimeRequired)
        } else {
            match &self.inner.backend {
                AsyncBackend::Single(single) => {
                    let conn = if allow_transport_retry {
                        self.connect_single_slot(single).await
                    } else {
                        self.connect_single_no_retry_slot(single).await
                    };
                    match conn {
                        Ok(mut connection) => command
                            .query_async(&mut connection)
                            .await
                            .map_err(|error| RedisError::from_upstream(&error)),
                        Err(error) => Err(error),
                    }
                }
                #[cfg(feature = "cluster-async")]
                AsyncBackend::Cluster(cluster) => {
                    let conn = if allow_transport_retry {
                        self.connect_cluster_slot(&cluster.connection, &cluster.client)
                            .await
                    } else {
                        self.connect_cluster_slot(
                            &cluster.no_retry_connection,
                            &cluster.no_retry_client,
                        )
                        .await
                    };
                    match conn {
                        Ok(mut connection) => command
                            .query_async(&mut connection)
                            .await
                            .map_err(|error| RedisError::from_upstream(&error)),
                        Err(error) => Err(error),
                    }
                }
                #[cfg(all(feature = "cluster", not(feature = "cluster-async")))]
                AsyncBackend::UnsupportedCluster => Err(RedisError::UnsupportedMode),
            }
        };
        telemetry::record_command("async", backend_label, &result, false, started);
        result
    }

    /// 单机普通命令单飞建连。
    async fn connect_single_slot(
        &self,
        single: &AsyncSingleBackend,
    ) -> Result<ConnectionManager, RedisError> {
        self.connect_manager_slot(&single.manager, &single.client, ASYNC_RECONNECT_RETRIES)
            .await
    }

    /// 单机非幂等写脚本专用的零自动重发单飞建连（不静默重发在途写命令）。
    async fn connect_single_no_retry_slot(
        &self,
        single: &AsyncSingleBackend,
    ) -> Result<ConnectionManager, RedisError> {
        self.connect_manager_slot(&single.no_retry_manager, &single.client, 0)
            .await
    }

    /// 按指定重发次数在锁外单飞初始化 `ConnectionManager`。
    async fn connect_manager_slot(
        &self,
        slot: &SingleFlightSlot<ConnectionManager>,
        client: &UpstreamClient,
        retries: usize,
    ) -> Result<ConnectionManager, RedisError> {
        let client = client.clone();
        let limits = self.inner.limits;
        slot.get_or_connect(move || async move {
            let config = ConnectionManagerConfig::new()
                .set_number_of_retries(retries)
                .set_max_delay(ASYNC_RECONNECT_MAX_DELAY)
                .set_connection_timeout(Some(limits.connection_timeout))
                .set_response_timeout(Some(limits.response_timeout));
            let started = telemetry::start_timer();
            let result = client
                .get_connection_manager_with_config(config)
                .await
                .map_err(|error| RedisError::from_upstream(&error));
            match &result {
                Ok(_) => telemetry::record_connection(
                    "connection_manager_init",
                    "single",
                    "ready",
                    None,
                    started,
                ),
                Err(error) => telemetry::record_connection(
                    "connection_manager_init",
                    "single",
                    "error",
                    Some(error),
                    started,
                ),
            }
            result
        })
        .await
    }

    /// 异步 Cluster 锁外单飞建连（彻底消除持锁 `.await` 与取消阻塞）。
    #[cfg(feature = "cluster-async")]
    async fn connect_cluster_slot(
        &self,
        slot: &SingleFlightSlot<AsyncClusterConnection>,
        client: &ClusterClient,
    ) -> Result<AsyncClusterConnection, RedisError> {
        let client = client.clone();
        slot.get_or_connect(move || async move {
            let started = telemetry::start_timer();
            let result = client
                .get_async_connection()
                .await
                .map_err(|error| RedisError::from_upstream(&error));
            match &result {
                Ok(_) => {
                    telemetry::record_connection("connection", "cluster", "success", None, started)
                }
                Err(error) => telemetry::record_connection(
                    "connection",
                    "cluster",
                    "error",
                    Some(error),
                    started,
                ),
            }
            result
        })
        .await
    }
}
