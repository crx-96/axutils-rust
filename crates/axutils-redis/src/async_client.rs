//! 正交异步 Redis 客户端 [`AsyncRedisClient`]（需要 `async` feature）。
//!
//! 核心架构特性：
//! - 单机与异步 Cluster 统一通过锁外 [`SingleFlightSlot`] 完成首连单飞握手：绝不持锁 `.await`，
//!   并发首连共享同一握手轮次，Leader 取消时由等待者无缝接手，失败后下一轮自动重置重试，
//!   成功后写入无锁 `OnceLock` 快路径；
//! - 单机异步 `MULTI/EXEC` 事务升级为 `Semaphore` + 短锁空闲栈 [`AsyncTransactionPool`]，
//!   支持最多 `pool_size` 笔并发事务并在超时、取消或传输错误时安全回收并发槽位与淘汰受损连接；
//! - 全部 48 类命令复用 [`crate::commands::CommandSpec`]，彻底消除 `_async` 后缀与逻辑重复。

use std::{
    fmt,
    future::Future,
    sync::{Arc, Mutex as StdMutex, OnceLock, PoisonError},
    time::Duration,
};

use redis::{
    AsyncConnectionConfig, Client as UpstreamClient, Cmd, FromRedisValue,
    aio::{ConnectionManager, ConnectionManagerConfig, MultiplexedConnection},
    pipe,
};
#[cfg(feature = "cluster-async")]
use redis::{cluster::ClusterClient, cluster_async::ClusterConnection as AsyncClusterConnection};
use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    runtime::Handle as RuntimeHandle,
    sync::{Mutex as AsyncMutex, OnceCell, Semaphore},
    time::timeout as tokio_timeout,
};

use crate::{
    commands::{
        self, CommandSpec, DeleteManySpec, HashEntries, HashFieldScalarSpec, HgetBytesSpec,
        HgetSpec, HgetallBytesSpec, HgetallSpec, HsetBytesSpec, HsetManyBytesSpec, HsetManySpec,
        HsetSpec, KeyEncodedScalarSpec, KeyExpireSpec, KeyGetBytesSpec, KeyGetEncodedSpec,
        KeyIntSpec, KeyScalarSpec, LockAcquireSpec, LrangeSpec, MgetBytesSpec, MgetSpec,
        MsetBytesSpec, MsetSpec, PingSpec, PreparedCommand, SetBytesNxSpec, SetBytesSpec,
        SetEncodedSpec, SetNxEncodedSpec, SmembersSpec,
    },
    config::{
        ASYNC_RECONNECT_MAX_DELAY, ASYNC_RECONNECT_RETRIES, RedisConfig, RedisLimits, RedisMode,
    },
    error::RedisError,
    lock::{self, RedisAsyncLockGuard},
    script::{EvalSpec, RedisScriptReply},
    telemetry,
    transaction::RedisTransaction,
};

/// 锁外单飞连接槽：常规热路径零锁克隆，首连期通过 `Arc<OnceCell>` 共享握手且支持取消接手。
struct SingleFlightSlot<C> {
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

/// 有界并发异步事务连接池：以 `Semaphore` 限制并发数，以短临界区同步锁复用空闲连接。
struct AsyncTransactionPool {
    /// 限制最大并发在途事务数（与 `RedisLimits::pool_size` 一致）。
    permits: Semaphore,
    /// 空闲健康事务连接栈（绝不持锁 `.await`）。
    idle: StdMutex<Vec<MultiplexedConnection>>,
}

impl AsyncTransactionPool {
    /// 构造最大并发度为 `max_size` 的有界异步事务连接池。
    fn new(max_size: usize) -> Self {
        Self {
            permits: Semaphore::new(max_size.max(1)),
            idle: StdMutex::new(Vec::with_capacity(max_size.min(8))),
        }
    }

    /// 尝试弹出一条空闲复用连接。
    fn pop_idle(&self) -> Option<MultiplexedConnection> {
        self.idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
    }

    /// 将仍处于健康协议边界的事务连接归还至空闲栈。
    fn push_idle(&self, conn: MultiplexedConnection) {
        self.idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(conn);
    }
}

/// 单机异步后端状态。
struct AsyncSingleBackend {
    /// 仅包含连接参数的不可变上游客户端。
    client: UpstreamClient,
    /// 普通命令使用的可重连 `ConnectionManager` 单飞槽。
    manager: SingleFlightSlot<ConnectionManager>,
    /// 非幂等写脚本（`EVAL`）专用的零自动重发 `ConnectionManager` 单飞槽（惰性建连）。
    no_retry_manager: SingleFlightSlot<ConnectionManager>,
    /// 与普通命令隔离的有界并发 `MULTI/EXEC` 事务连接池。
    tx_pool: AsyncTransactionPool,
}

/// 集群异步后端状态（锁外 `OnceCell` 单飞握手，彻底消除持锁 `.await` 雪崩）。
#[cfg(feature = "cluster-async")]
struct AsyncClusterBackend {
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
enum AsyncBackend {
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
struct AsyncRedisClientInner {
    /// 不可变运行预算与拓扑摘要。
    limits: RedisLimits,
    /// 异步连接后端。
    backend: AsyncBackend,
}

/// 正交异步 Redis 客户端（支持单机与可选 `cluster-async` 拓扑）。
///
/// 构造阶段不要求 Tokio runtime 也不建立网络连接；首次命令在调用方 Tokio runtime 中
/// 执行锁外单飞握手；`Clone` 仅增加 `Arc` 引用计数并共享底层连接管理器与并发事务池。
#[derive(Clone)]
pub struct AsyncRedisClient {
    /// 共享异步连接后端与不可变运行预算。
    inner: Arc<AsyncRedisClientInner>,
}

impl fmt::Debug for AsyncRedisClient {
    /// 仅输出脱敏预算摘要，绝不暴露连接地址、用户名或密码。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AsyncRedisClient")
            .field("config", &self.inner.limits)
            .finish()
    }
}

impl AsyncRedisClient {
    /// 根据已校验 [`RedisConfig`] 构造异步客户端（惰性建连，不要求当前存在 runtime）。
    pub fn new(config: RedisConfig) -> Result<Self, RedisError> {
        let limits = config.limits;
        let backend = match &config.mode {
            RedisMode::Single(endpoint) => {
                let client = UpstreamClient::open(endpoint.to_connection_info())
                    .map_err(|_| RedisError::invalid_config("url"))?;
                AsyncBackend::Single(Box::new(AsyncSingleBackend {
                    client,
                    manager: SingleFlightSlot::default(),
                    no_retry_manager: SingleFlightSlot::default(),
                    tx_pool: AsyncTransactionPool::new(limits.pool_size),
                }))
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
                AsyncBackend::Cluster(Box::new(AsyncClusterBackend {
                    client,
                    no_retry_client,
                    connection: SingleFlightSlot::default(),
                    no_retry_connection: SingleFlightSlot::default(),
                }))
            }
            #[cfg(all(feature = "cluster", not(feature = "cluster-async")))]
            RedisMode::Cluster(_) => AsyncBackend::UnsupportedCluster,
        };

        // `config` 在此处离开作用域，受 `Zeroizing<String>` 保护的密码缓冲立即自动清零。
        Ok(Self {
            inner: Arc::new(AsyncRedisClientInner { limits, backend }),
        })
    }

    /// 返回当前客户端是否运行在 Cluster 拓扑模式。
    pub fn is_cluster(&self) -> bool {
        self.inner.limits.is_cluster
    }

    /// 统一执行任意 [`CommandSpec`] 规格：本地同步校验/同槽检查 -> 异步后端执行 -> 预算解码。
    ///
    /// 校验与编码在构造异步状态机前同步完成，并将规格类型擦除为 `(S::Wire, S::Output)`，
    /// 避免调用方传入的借用迭代器或闭包滞留在 `Future` 状态中影响 `Send` 推导。
    fn run_spec<'a, S: CommandSpec>(
        &'a self,
        spec: S,
    ) -> impl Future<Output = Result<S::Output, RedisError>> + 'a
    where
        S::Wire: 'a,
        S::Output: 'a,
    {
        let prepared = spec.validate_and_encode(&self.inner.limits);
        self.execute_prepared::<S::Wire, S::Output>(prepared, S::decode, true)
    }

    /// 面向非幂等写脚本的规格执行路径：单机与 Cluster 后端均禁绝传输层自动重发。
    fn run_spec_no_retry<'a, S: CommandSpec>(
        &'a self,
        spec: S,
    ) -> impl Future<Output = Result<S::Output, RedisError>> + 'a
    where
        S::Wire: 'a,
        S::Output: 'a,
    {
        let prepared = spec.validate_and_encode(&self.inner.limits);
        self.execute_prepared::<S::Wire, S::Output>(prepared, S::decode, false)
    }

    /// 执行已校验命令并通过函数指针完成响应预算校验与解码（不包含原始输入迭代器类型）。
    async fn execute_prepared<W, O>(
        &self,
        prepared: Result<PreparedCommand<O>, RedisError>,
        decode: fn(W, &RedisLimits) -> Result<O, RedisError>,
        allow_transport_retry: bool,
    ) -> Result<O, RedisError>
    where
        W: FromRedisValue,
    {
        let cmd = match prepared? {
            PreparedCommand::ShortCircuit(out) => return Ok(out),
            PreparedCommand::Send(cmd) => cmd,
        };
        let wire: W = self
            .execute_async_with_retry(&cmd, allow_transport_retry)
            .await?;
        decode(wire, &self.inner.limits)
    }

    /// 在当前 Tokio runtime 上执行单条已校验异步命令并记录脱敏观测事件。
    async fn execute_async<T: FromRedisValue>(&self, command: &Cmd) -> Result<T, RedisError> {
        self.execute_async_with_retry(command, true).await
    }

    /// 在当前 Tokio runtime 上按重试策略执行单条已校验异步命令。
    async fn execute_async_with_retry<T: FromRedisValue>(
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

    /// 供 [`RedisAsyncLockGuard`] 执行带 token 校验的异步 Lua 释放脚本。
    pub(crate) async fn release_lock_async(
        &self,
        key: &[u8],
        token: &[u8],
    ) -> Result<i64, RedisError> {
        let command = lock::release_command(key, token);
        self.execute_async(&command).await
    }

    /// 供 [`RedisAsyncLockGuard`] 执行带 token 校验的异步 Lua 续租脚本。
    pub(crate) async fn renew_lock_async(
        &self,
        key: &[u8],
        token: &[u8],
        ttl_millis: i64,
    ) -> Result<i64, RedisError> {
        let command = lock::renew_command(key, token, ttl_millis);
        self.execute_async(&command).await
    }

    // =========================================================================
    // 有界并发异步事务
    // =========================================================================

    /// 异步执行单机原子 `MULTI/EXEC` 事务（支持最多 `pool_size` 笔并发事务）。
    ///
    /// 回调为一次性同步排队闭包；Cluster 模式直接返回 [`RedisError::UnsupportedMode`]，
    /// 缺少 Tokio runtime 返回 [`RedisError::RuntimeRequired`]。在途期间若 future 被取消，
    /// 独占事务连接将直接丢弃而不污染池中其他事务，同时并发许可自动归还。
    pub async fn transaction<F>(&self, callback: F) -> Result<(), RedisError>
    where
        F: FnOnce(&mut RedisTransaction) -> Result<(), RedisError>,
    {
        #[cfg(not(feature = "cluster"))]
        let AsyncBackend::Single(single) = &self.inner.backend;
        #[cfg(feature = "cluster")]
        let AsyncBackend::Single(single) = &self.inner.backend else {
            return Err(RedisError::UnsupportedMode);
        };

        if RuntimeHandle::try_current().is_err() {
            return Err(RedisError::RuntimeRequired);
        }

        let mut transaction = RedisTransaction::new(&self.inner.limits);
        callback(&mut transaction)?;
        if transaction.is_empty() {
            return Ok(());
        }

        // 先在 pool_checkout_timeout 预算内获取并发事务槽位，随后锁外建连或复用空闲连接。
        let _permit = tokio_timeout(
            self.inner.limits.pool_checkout_timeout,
            single.tx_pool.permits.acquire(),
        )
        .await
        .map_err(|_| RedisError::Timeout)?
        .map_err(|_| RedisError::Pool)?;

        let mut connection = match single.tx_pool.pop_idle() {
            Some(connection) => connection,
            None => {
                let config = AsyncConnectionConfig::new()
                    .set_connection_timeout(Some(self.inner.limits.connection_timeout))
                    .set_response_timeout(Some(self.inner.limits.response_timeout));
                single
                    .client
                    .get_multiplexed_async_connection_with_config(&config)
                    .await
                    .map_err(|error| RedisError::from_upstream(&error))?
            }
        };

        let mut pipeline = pipe();
        pipeline.atomic();
        for command in transaction.into_commands() {
            pipeline.add_command(command);
        }

        match pipeline.exec_async(&mut connection).await {
            Ok(()) => {
                single.tx_pool.push_idle(connection);
                Ok(())
            }
            Err(error) => {
                let mapped = RedisError::from_upstream(&error);
                if !mapped.should_discard_connection(true) {
                    single.tx_pool.push_idle(connection);
                }
                Err(RedisError::transaction_failure(error))
            }
        }
    }

    // =========================================================================
    // 字符串与租约锁（11 类命令，无 `_async` 后缀）
    // =========================================================================

    /// 异步读取 MessagePack 值；key 不存在时返回 `None`。
    pub async fn get<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(KeyGetEncodedSpec::new("GET", key_value))
            .await
    }

    /// 异步读取 raw 字节；key 不存在时返回 `None`。
    pub async fn get_bytes<K: AsRef<[u8]>>(
        &self,
        key_value: K,
    ) -> Result<Option<Vec<u8>>, RedisError> {
        self.run_spec(KeyGetBytesSpec::new("GET", key_value)).await
    }

    /// 异步写入 MessagePack 值。
    pub async fn set<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<(), RedisError> {
        self.run_spec(SetEncodedSpec::new(key_value, value, None, false))
            .await
    }

    /// 异步写入 raw 字节。
    pub async fn set_bytes<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        value: V,
    ) -> Result<(), RedisError> {
        self.run_spec(SetBytesSpec::new(key_value, value, None))
            .await
    }

    /// 异步使用原子 `SET ... PX` 写入带毫秒 TTL 的 MessagePack 值。
    pub async fn set_with_expiry<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        self.run_spec(SetEncodedSpec::new(key_value, value, Some(ttl), false))
            .await
    }

    /// 异步使用原子 `SET ... PX` 写入带毫秒 TTL 的 raw 字节。
    pub async fn set_bytes_with_expiry<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        value: V,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        self.run_spec(SetBytesSpec::new(key_value, value, Some(ttl)))
            .await
    }

    /// 异步仅在 key 不存在时写入 MessagePack 值，返回是否写入成功。
    pub async fn set_nx<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<bool, RedisError> {
        self.run_spec(SetNxEncodedSpec::new(key_value, value, None))
            .await
    }

    /// 异步仅在 key 不存在时以原子 `SET ... PX NX` 写入带 TTL 的 MessagePack 值。
    pub async fn set_nx_with_expiry<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
        ttl: Duration,
    ) -> Result<bool, RedisError> {
        self.run_spec(SetNxEncodedSpec::new(key_value, value, Some(ttl)))
            .await
    }

    /// 异步仅在 key 不存在时写入 raw 字节，返回是否写入成功。
    pub async fn set_bytes_nx<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        value: V,
    ) -> Result<bool, RedisError> {
        self.run_spec(SetBytesNxSpec::new(key_value, value, None))
            .await
    }

    /// 异步仅在 key 不存在时以原子 `SET ... PX NX` 写入带 TTL 的 raw 字节。
    pub async fn set_bytes_nx_with_expiry<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        value: V,
        ttl: Duration,
    ) -> Result<bool, RedisError> {
        self.run_spec(SetBytesNxSpec::new(key_value, value, Some(ttl)))
            .await
    }

    /// 异步尝试获取带 32 字节 CSPRNG token 与 TTL 的单键租约锁；抢锁失败返回 `Ok(None)`。
    pub async fn try_lock<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        ttl: Duration,
    ) -> Result<Option<RedisAsyncLockGuard>, RedisError> {
        let key_bytes = commands::validate_key(&key_value, &self.inner.limits)?;
        let (ttl_millis, effective_ttl) = lock::lock_ttl(ttl)?;
        let token = lock::generate_token()?;
        let acquired = self
            .run_spec(LockAcquireSpec::new(key_bytes, &token, ttl_millis))
            .await?;
        if acquired {
            Ok(Some(RedisAsyncLockGuard::new(
                self.clone(),
                key_bytes.to_vec(),
                token,
                effective_ttl,
            )))
        } else {
            Ok(None)
        }
    }

    // =========================================================================
    // 键与批量操作（7 类命令）
    // =========================================================================

    /// 异步删除单个 key 并返回实际删除数量。
    pub async fn delete<K: AsRef<[u8]>>(&self, key_value: K) -> Result<u64, RedisError> {
        self.run_spec(KeyScalarSpec::new("DEL", key_value)).await
    }

    /// 异步有界批量删除 key，Cluster 模式发送前校验全部 key 同槽。
    pub async fn delete_many<I, K>(&self, keys: I) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = K>,
        K: AsRef<[u8]>,
    {
        self.run_spec(DeleteManySpec::new(keys)).await
    }

    /// 异步判断 key 是否存在。
    pub async fn exists<K: AsRef<[u8]>>(&self, key_value: K) -> Result<bool, RedisError> {
        self.run_spec(KeyScalarSpec::new("EXISTS", key_value)).await
    }

    /// 异步按输入顺序批量读取 MessagePack 值，Cluster 模式发送前校验同槽。
    pub async fn mget<I, K, T>(&self, keys: I) -> Result<Vec<Option<T>>, RedisError>
    where
        I: IntoIterator<Item = K>,
        K: AsRef<[u8]>,
        T: DeserializeOwned,
    {
        self.run_spec(MgetSpec::new(keys)).await
    }

    /// 异步按输入顺序批量读取 raw 字节，Cluster 模式发送前校验同槽。
    pub async fn mget_bytes<I, K>(&self, keys: I) -> Result<Vec<Option<Vec<u8>>>, RedisError>
    where
        I: IntoIterator<Item = K>,
        K: AsRef<[u8]>,
    {
        self.run_spec(MgetBytesSpec::new(keys)).await
    }

    /// 异步有界批量写入 MessagePack 值，Cluster 模式发送前校验同槽。
    pub async fn mset<I, K, T>(&self, entries: I) -> Result<(), RedisError>
    where
        I: IntoIterator<Item = (K, T)>,
        K: AsRef<[u8]>,
        T: Serialize,
    {
        self.run_spec(MsetSpec::new(entries)).await
    }

    /// 异步有界批量写入 raw 字节，Cluster 模式发送前校验同槽。
    pub async fn mset_bytes<I, K, V>(&self, entries: I) -> Result<(), RedisError>
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<[u8]>,
        V: AsRef<[u8]>,
    {
        self.run_spec(MsetBytesSpec::new(entries)).await
    }

    // =========================================================================
    // Hash 操作（11 类命令）
    // =========================================================================

    /// 异步读取 Hash 中的 MessagePack 值；field 不存在时返回 `None`。
    pub async fn hget<K: AsRef<[u8]>, F: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(HgetSpec::new(key_value, field_value)).await
    }

    /// 异步读取 Hash 中的 raw 字节；field 不存在时返回 `None`。
    pub async fn hget_bytes<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<Option<Vec<u8>>, RedisError> {
        self.run_spec(HgetBytesSpec::new(key_value, field_value))
            .await
    }

    /// 异步写入单个 MessagePack Hash field，返回新增 field 数量。
    pub async fn hset<K: AsRef<[u8]>, F: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        field_value: F,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(HsetSpec::new(key_value, field_value, value))
            .await
    }

    /// 异步写入单个 raw Hash field，返回新增 field 数量。
    pub async fn hset_bytes<K: AsRef<[u8]>, F: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
        value: V,
    ) -> Result<u64, RedisError> {
        self.run_spec(HsetBytesSpec::new(key_value, field_value, value))
            .await
    }

    /// 异步读取 Hash 全部 field 与 MessagePack 值，保留 Redis 返回顺序。
    pub async fn hgetall<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Vec<(Vec<u8>, T)>, RedisError> {
        self.run_spec(HgetallSpec::new(key_value)).await
    }

    /// 异步读取 Hash 全部 field 与 raw 值，保留 Redis 返回顺序。
    pub async fn hgetall_bytes<K: AsRef<[u8]>>(
        &self,
        key_value: K,
    ) -> Result<HashEntries, RedisError> {
        self.run_spec(HgetallBytesSpec::new(key_value)).await
    }

    /// 异步删除单个 Hash field 并返回实际删除数量。
    pub async fn hdel<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<u64, RedisError> {
        self.run_spec(HashFieldScalarSpec::new("HDEL", key_value, field_value))
            .await
    }

    /// 异步判断 Hash field 是否存在。
    pub async fn hexists<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<bool, RedisError> {
        self.run_spec(HashFieldScalarSpec::new("HEXISTS", key_value, field_value))
            .await
    }

    /// 异步返回 Hash 的 field 数量。
    pub async fn hlen<K: AsRef<[u8]>>(&self, key_value: K) -> Result<u64, RedisError> {
        self.run_spec(KeyScalarSpec::new("HLEN", key_value)).await
    }

    /// 异步有界批量写入 MessagePack Hash field，返回新增 field 数量。
    pub async fn hset_many<I, K, F, T>(&self, key_value: K, entries: I) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = (F, T)>,
        K: AsRef<[u8]>,
        F: AsRef<[u8]>,
        T: Serialize,
    {
        self.run_spec(HsetManySpec::new(key_value, entries)).await
    }

    /// 异步有界批量写入 raw Hash field，返回新增 field 数量。
    pub async fn hset_many_bytes<I, K, F, V>(
        &self,
        key_value: K,
        entries: I,
    ) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = (F, V)>,
        K: AsRef<[u8]>,
        F: AsRef<[u8]>,
        V: AsRef<[u8]>,
    {
        self.run_spec(HsetManyBytesSpec::new(key_value, entries))
            .await
    }

    // =========================================================================
    // TTL、计数器、列表、集合与探活（19 类命令）
    // =========================================================================

    /// 异步以秒为单位设置 key 的 TTL，返回 key 是否存在。
    pub async fn expire<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        ttl: Duration,
    ) -> Result<bool, RedisError> {
        self.run_spec(KeyExpireSpec::new(key_value, ttl, false))
            .await
    }

    /// 异步以毫秒为单位设置 key 的 TTL，返回 key 是否存在。
    pub async fn pexpire<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        ttl: Duration,
    ) -> Result<bool, RedisError> {
        self.run_spec(KeyExpireSpec::new(key_value, ttl, true))
            .await
    }

    /// 异步移除 key 的过期时间，返回是否生效。
    pub async fn persist<K: AsRef<[u8]>>(&self, key_value: K) -> Result<bool, RedisError> {
        self.run_spec(KeyScalarSpec::new("PERSIST", key_value))
            .await
    }

    /// 异步返回 key 剩余 TTL 秒数（`-1` 无过期，`-2` 不存在）。
    pub async fn ttl<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.run_spec(KeyScalarSpec::new("TTL", key_value)).await
    }

    /// 异步返回 key 剩余 TTL 毫秒数（`-1` 无过期，`-2` 不存在）。
    pub async fn pttl<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.run_spec(KeyScalarSpec::new("PTTL", key_value)).await
    }

    /// 异步将 key 作为 Redis 原生十进制整数加一。
    pub async fn incr<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.incr_by(key_value, 1).await
    }

    /// 异步将 key 作为 Redis 原生十进制整数增加指定值。
    pub async fn incr_by<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        amount: i64,
    ) -> Result<i64, RedisError> {
        self.run_spec(KeyIntSpec::new("INCRBY", key_value, amount))
            .await
    }

    /// 异步将 key 作为 Redis 原生十进制整数减一。
    pub async fn decr<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.decr_by(key_value, 1).await
    }

    /// 异步将 key 作为 Redis 原生十进制整数减少指定值。
    pub async fn decr_by<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        amount: i64,
    ) -> Result<i64, RedisError> {
        self.run_spec(KeyIntSpec::new("DECRBY", key_value, amount))
            .await
    }

    /// 异步从列表左侧压入 MessagePack 值，返回列表新长度。
    pub async fn lpush<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("LPUSH", key_value, value))
            .await
    }

    /// 异步从列表右侧压入 MessagePack 值，返回列表新长度。
    pub async fn rpush<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("RPUSH", key_value, value))
            .await
    }

    /// 异步从列表左侧弹出一个 MessagePack 值。
    pub async fn lpop<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(KeyGetEncodedSpec::new("LPOP", key_value))
            .await
    }

    /// 异步从列表右侧弹出一个 MessagePack 值。
    pub async fn rpop<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(KeyGetEncodedSpec::new("RPOP", key_value))
            .await
    }

    /// 异步按闭区间读取列表中的 MessagePack 元素。
    pub async fn lrange<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
        start: isize,
        stop: isize,
    ) -> Result<Vec<T>, RedisError> {
        self.run_spec(LrangeSpec::new(key_value, start, stop)).await
    }

    /// 异步向集合加入 MessagePack 成员，返回新增成员数量。
    pub async fn sadd<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("SADD", key_value, value))
            .await
    }

    /// 异步从集合移除 MessagePack 成员，返回实际移除数量。
    pub async fn srem<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("SREM", key_value, value))
            .await
    }

    /// 异步判断集合是否包含给定 MessagePack 成员。
    pub async fn sismember<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<bool, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("SISMEMBER", key_value, value))
            .await
    }

    /// 异步读取集合全部 MessagePack 成员（不保证返回顺序）。
    pub async fn smembers<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Vec<T>, RedisError> {
        self.run_spec(SmembersSpec::new(key_value)).await
    }

    /// 异步发送 `PING` 探活命令并返回服务端响应。
    pub async fn ping(&self) -> Result<String, RedisError> {
        self.run_spec(PingSpec).await
    }

    // =========================================================================
    // 有界原子 Lua 脚本执行
    // =========================================================================

    /// 异步执行有界原子 Lua 脚本（`EVAL`），单机与 Cluster 后端均使用独立零重发连接
    /// 槽位（`retries = 0`）以防止在途非幂等写脚本被底层静默重发（Cluster 发生运行期
    /// 槽位迁移时将直接返回错误交由调用方决策）。
    ///
    /// 本地校验脚本非空与字节预算、每个 key 与 arg 的单值与累计批量预算，并在 Cluster
    /// 模式下校验所有 `keys` 落在同一 hash slot；响应解码强制深度、集合项数与总字节上限。
    pub async fn eval<K, A>(
        &self,
        script: &str,
        keys: impl IntoIterator<Item = K>,
        args: impl IntoIterator<Item = A>,
    ) -> Result<RedisScriptReply, RedisError>
    where
        K: AsRef<[u8]>,
        A: AsRef<[u8]>,
    {
        self.run_spec_no_retry(EvalSpec::new(false, script, keys, args))
            .await
    }

    /// 异步执行只读 Lua 脚本（`EVAL_RO`），要求 Redis 7.0+ 且脚本禁止写命令。
    ///
    /// 复用完整的本地输入预算、Cluster 同槽检查与有界响应解码保护链。
    pub async fn eval_ro<K, A>(
        &self,
        script: &str,
        keys: impl IntoIterator<Item = K>,
        args: impl IntoIterator<Item = A>,
    ) -> Result<RedisScriptReply, RedisError>
    where
        K: AsRef<[u8]>,
        A: AsRef<[u8]>,
    {
        self.run_spec(EvalSpec::new(true, script, keys, args)).await
    }
}
