//! 正交同步 Redis 客户端 [`RedisClient`]（需要 `sync` feature）。
//!
//! 内部采用自研零后台线程 [`SyncPool`]（锁外建连 + checkout 惰性淘汰），彻底移除 `r2d2`；
//! 全部 48 类命令均复用 [`crate::commands::CommandSpec`]，与异步客户端共享同一份校验、
//! 同槽检查与解码实现，且无任何 `_sync`/`_async` 冗余后缀。

use std::{fmt, sync::Arc, time::Duration};

#[cfg(feature = "cluster")]
use redis::cluster::{ClusterClient, ClusterConnection};
use redis::{Client as UpstreamClient, Cmd, Connection, ConnectionLike, FromRedisValue, pipe};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    commands::{
        self, CommandSpec, DeleteManySpec, HashEntries, HashFieldScalarSpec, HgetBytesSpec,
        HgetSpec, HgetallBytesSpec, HgetallSpec, HsetBytesSpec, HsetManyBytesSpec, HsetManySpec,
        HsetSpec, KeyEncodedScalarSpec, KeyExpireSpec, KeyGetBytesSpec, KeyGetEncodedSpec,
        KeyIntSpec, KeyScalarSpec, LockAcquireSpec, LrangeSpec, MgetBytesSpec, MgetSpec,
        MsetBytesSpec, MsetSpec, PingSpec, PreparedCommand, SetBytesNxSpec, SetBytesSpec,
        SetEncodedSpec, SetNxEncodedSpec, SmembersSpec,
    },
    config::{RedisConfig, RedisLimits, RedisMode},
    error::RedisError,
    lock::{self, RedisLockGuard},
    pool::{ConnectionFactory, SyncPool},
    script::{EvalSpec, RedisScriptReply},
    telemetry,
    transaction::RedisTransaction,
};

/// 单机同步连接工厂（仅在池互斥锁外部建连，并直接返回强类型 [`RedisError`]）。
struct SingleFactory {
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
struct ClusterFactory {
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
struct SyncClusterBackend {
    /// 常规命令与只读脚本连接池。
    pool: SyncPool<ClusterFactory>,
    /// 非幂等写脚本（`EVAL`）专用零重发连接池（`retries(0)`）。
    no_retry_pool: SyncPool<ClusterFactory>,
}

/// 同步后端拓扑枚举：构造期确定，执行期不隐式切换。
enum SyncBackend {
    /// 单机同步连接池（装箱以与集群变体保持等宽）。
    Single(Box<SyncPool<SingleFactory>>),
    /// 集群同步连接池（装箱以消除变体体积差）。
    #[cfg(feature = "cluster")]
    Cluster(Box<SyncClusterBackend>),
}

/// 同步客户端共享内部状态（不含原始凭据副本，仅保存脱敏预算与连接池）。
struct RedisClientInner {
    /// 不可变运行预算与拓扑摘要。
    limits: RedisLimits,
    /// 同步连接池后端。
    backend: SyncBackend,
}

/// 正交同步 Redis 客户端（支持单机与可选 `cluster` 拓扑）。
///
/// 构造阶段不建立网络连接，也不会启动任何后台线程；`Clone` 仅增加 `Arc` 引用计数，
/// 共享同一有界同步连接池。所有命令均在调用线程同步执行，不依赖 Tokio runtime。
#[derive(Clone)]
pub struct RedisClient {
    /// 共享连接池与不可变运行预算。
    inner: Arc<RedisClientInner>,
}

impl fmt::Debug for RedisClient {
    /// 仅输出脱敏预算摘要，绝不暴露连接地址、用户名或密码。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RedisClient")
            .field("config", &self.inner.limits)
            .finish()
    }
}

impl RedisClient {
    /// 根据已校验 [`RedisConfig`] 构造同步客户端（惰性建连，零后台线程）。
    pub fn new(config: RedisConfig) -> Result<Self, RedisError> {
        let limits = config.limits;
        let backend = match &config.mode {
            RedisMode::Single(endpoint) => {
                let client = UpstreamClient::open(endpoint.to_connection_info())
                    .map_err(|_| RedisError::invalid_config("url"))?;
                let factory = SingleFactory {
                    client,
                    connection_timeout: limits.connection_timeout,
                    response_timeout: limits.response_timeout,
                };
                SyncBackend::Single(Box::new(SyncPool::new(
                    factory,
                    limits.pool_size,
                    limits.pool_checkout_timeout,
                    limits.idle_timeout,
                    limits.max_lifetime,
                )))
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
                SyncBackend::Cluster(Box::new(SyncClusterBackend {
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
                }))
            }
        };

        // `config` 在此处离开作用域，受 `Zeroizing<String>` 保护的密码缓冲立即自动清零。
        Ok(Self {
            inner: Arc::new(RedisClientInner { limits, backend }),
        })
    }

    /// 返回当前客户端是否运行在 Cluster 拓扑模式。
    pub fn is_cluster(&self) -> bool {
        self.inner.limits.is_cluster
    }

    /// 统一执行任意 [`CommandSpec`] 规格：本地校验/同槽检查 -> 同步池执行 -> 预算解码。
    fn run_spec<S: CommandSpec>(&self, spec: S) -> Result<S::Output, RedisError> {
        self.run_spec_with_retry(spec, true)
    }

    /// 面向非幂等写脚本的同步执行路径：单机与 Cluster 均禁用底层自动重发。
    fn run_spec_no_retry<S: CommandSpec>(&self, spec: S) -> Result<S::Output, RedisError> {
        self.run_spec_with_retry(spec, false)
    }

    /// 按指定重试策略执行已校验 [`CommandSpec`] 规格。
    fn run_spec_with_retry<S: CommandSpec>(
        &self,
        spec: S,
        allow_transport_retry: bool,
    ) -> Result<S::Output, RedisError> {
        let cmd = match spec.validate_and_encode(&self.inner.limits)? {
            PreparedCommand::ShortCircuit(out) => return Ok(out),
            PreparedCommand::Send(cmd) => cmd,
        };
        let wire: S::Wire = self.execute_sync_with_retry(&cmd, allow_transport_retry)?;
        S::decode(wire, &self.inner.limits)
    }

    /// 从同步池借出连接并执行单条已校验命令，记录脱敏惰性观测事件。
    fn execute_sync<T: FromRedisValue>(&self, command: &Cmd) -> Result<T, RedisError> {
        self.execute_sync_with_retry(command, true)
    }

    /// 按指定重试策略从同步池借出连接执行单条命令，并记录脱敏观测事件。
    fn execute_sync_with_retry<T: FromRedisValue>(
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

    /// 供 [`RedisLockGuard`] 执行带 token 校验的 Lua 释放脚本。
    pub(crate) fn release_lock_sync(&self, key: &[u8], token: &[u8]) -> Result<i64, RedisError> {
        let command = lock::release_command(key, token);
        self.execute_sync(&command)
    }

    /// 供 [`RedisLockGuard`] 执行带 token 校验的 Lua 续租脚本。
    pub(crate) fn renew_lock_sync(
        &self,
        key: &[u8],
        token: &[u8],
        ttl_millis: i64,
    ) -> Result<i64, RedisError> {
        let command = lock::renew_command(key, token, ttl_millis);
        self.execute_sync(&command)
    }

    // =========================================================================
    // 事务
    // =========================================================================

    /// 同步执行原子 `MULTI/EXEC` 事务。
    ///
    /// 回调仅用于本地排队写入命令；回调返回错误或未排队任何命令时不获取连接。
    /// Cluster 拓扑直接返回 [`RedisError::UnsupportedMode`]。
    pub fn transaction<F>(&self, callback: F) -> Result<(), RedisError>
    where
        F: FnOnce(&mut RedisTransaction) -> Result<(), RedisError>,
    {
        #[cfg(not(feature = "cluster"))]
        let SyncBackend::Single(pool) = &self.inner.backend;
        #[cfg(feature = "cluster")]
        let SyncBackend::Single(pool) = &self.inner.backend else {
            return Err(RedisError::UnsupportedMode);
        };

        let mut transaction = RedisTransaction::new(&self.inner.limits);
        callback(&mut transaction)?;
        if transaction.is_empty() {
            return Ok(());
        }

        let mut connection = pool.checkout()?;
        let mut pipeline = pipe();
        pipeline.atomic();
        for command in transaction.into_commands() {
            pipeline.add_command(command);
        }
        match pipeline.exec(&mut *connection) {
            Ok(()) => Ok(()),
            Err(error) => {
                let mapped = RedisError::from_upstream(&error);
                if mapped.should_discard_connection(connection.is_open()) {
                    connection.mark_broken();
                }
                Err(RedisError::transaction_failure(error))
            }
        }
    }

    // =========================================================================
    // 字符串与租约锁（11 类命令）
    // =========================================================================

    /// 读取 MessagePack 值；key 不存在时返回 `None`。
    pub fn get<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(KeyGetEncodedSpec::new("GET", key_value))
    }

    /// 读取 raw 字节；key 不存在时返回 `None`。
    pub fn get_bytes<K: AsRef<[u8]>>(&self, key_value: K) -> Result<Option<Vec<u8>>, RedisError> {
        self.run_spec(KeyGetBytesSpec::new("GET", key_value))
    }

    /// 写入 MessagePack 值。
    pub fn set<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<(), RedisError> {
        self.run_spec(SetEncodedSpec::new(key_value, value, None, false))
    }

    /// 写入 raw 字节。
    pub fn set_bytes<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        value: V,
    ) -> Result<(), RedisError> {
        self.run_spec(SetBytesSpec::new(key_value, value, None))
    }

    /// 使用原子 `SET ... PX` 写入带毫秒 TTL 的 MessagePack 值。
    pub fn set_with_expiry<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        self.run_spec(SetEncodedSpec::new(key_value, value, Some(ttl), false))
    }

    /// 使用原子 `SET ... PX` 写入带毫秒 TTL 的 raw 字节。
    pub fn set_bytes_with_expiry<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        value: V,
        ttl: Duration,
    ) -> Result<(), RedisError> {
        self.run_spec(SetBytesSpec::new(key_value, value, Some(ttl)))
    }

    /// 仅在 key 不存在时写入 MessagePack 值，返回是否写入成功。
    pub fn set_nx<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<bool, RedisError> {
        self.run_spec(SetNxEncodedSpec::new(key_value, value, None))
    }

    /// 仅在 key 不存在时以原子 `SET ... PX NX` 写入带 TTL 的 MessagePack 值。
    pub fn set_nx_with_expiry<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
        ttl: Duration,
    ) -> Result<bool, RedisError> {
        self.run_spec(SetNxEncodedSpec::new(key_value, value, Some(ttl)))
    }

    /// 仅在 key 不存在时写入 raw 字节，返回是否写入成功。
    pub fn set_bytes_nx<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        value: V,
    ) -> Result<bool, RedisError> {
        self.run_spec(SetBytesNxSpec::new(key_value, value, None))
    }

    /// 仅在 key 不存在时以原子 `SET ... PX NX` 写入带 TTL 的 raw 字节。
    pub fn set_bytes_nx_with_expiry<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        value: V,
        ttl: Duration,
    ) -> Result<bool, RedisError> {
        self.run_spec(SetBytesNxSpec::new(key_value, value, Some(ttl)))
    }

    /// 尝试获取带 32 字节 CSPRNG token 与 TTL 的单键租约锁；抢锁失败返回 `Ok(None)`。
    pub fn try_lock<K: AsRef<[u8]>>(
        &self,
        key_value: K,
        ttl: Duration,
    ) -> Result<Option<RedisLockGuard>, RedisError> {
        let key_bytes = commands::validate_key(&key_value, &self.inner.limits)?;
        let (ttl_millis, effective_ttl) = lock::lock_ttl(ttl)?;
        let token = lock::generate_token()?;
        let acquired = self.run_spec(LockAcquireSpec::new(key_bytes, &token, ttl_millis))?;
        if acquired {
            Ok(Some(RedisLockGuard::new(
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

    /// 删除单个 key 并返回实际删除数量。
    pub fn delete<K: AsRef<[u8]>>(&self, key_value: K) -> Result<u64, RedisError> {
        self.run_spec(KeyScalarSpec::new("DEL", key_value))
    }

    /// 有界批量删除 key，Cluster 模式发送前校验全部 key 同槽。
    pub fn delete_many<I, K>(&self, keys: I) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = K>,
        K: AsRef<[u8]>,
    {
        self.run_spec(DeleteManySpec::new(keys))
    }

    /// 判断 key 是否存在。
    pub fn exists<K: AsRef<[u8]>>(&self, key_value: K) -> Result<bool, RedisError> {
        self.run_spec(KeyScalarSpec::new("EXISTS", key_value))
    }

    /// 按输入顺序批量读取 MessagePack 值，Cluster 模式发送前校验同槽。
    pub fn mget<I, K, T>(&self, keys: I) -> Result<Vec<Option<T>>, RedisError>
    where
        I: IntoIterator<Item = K>,
        K: AsRef<[u8]>,
        T: DeserializeOwned,
    {
        self.run_spec(MgetSpec::new(keys))
    }

    /// 按输入顺序批量读取 raw 字节，Cluster 模式发送前校验同槽。
    pub fn mget_bytes<I, K>(&self, keys: I) -> Result<Vec<Option<Vec<u8>>>, RedisError>
    where
        I: IntoIterator<Item = K>,
        K: AsRef<[u8]>,
    {
        self.run_spec(MgetBytesSpec::new(keys))
    }

    /// 有界批量写入 MessagePack 值，Cluster 模式发送前校验同槽。
    pub fn mset<I, K, T>(&self, entries: I) -> Result<(), RedisError>
    where
        I: IntoIterator<Item = (K, T)>,
        K: AsRef<[u8]>,
        T: Serialize,
    {
        self.run_spec(MsetSpec::new(entries))
    }

    /// 有界批量写入 raw 字节，Cluster 模式发送前校验同槽。
    pub fn mset_bytes<I, K, V>(&self, entries: I) -> Result<(), RedisError>
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<[u8]>,
        V: AsRef<[u8]>,
    {
        self.run_spec(MsetBytesSpec::new(entries))
    }

    // =========================================================================
    // Hash 操作（11 类命令）
    // =========================================================================

    /// 读取 Hash 中的 MessagePack 值；field 不存在时返回 `None`。
    pub fn hget<K: AsRef<[u8]>, F: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(HgetSpec::new(key_value, field_value))
    }

    /// 读取 Hash 中的 raw 字节；field 不存在时返回 `None`。
    pub fn hget_bytes<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<Option<Vec<u8>>, RedisError> {
        self.run_spec(HgetBytesSpec::new(key_value, field_value))
    }

    /// 写入单个 MessagePack Hash field，返回新增 field 数量。
    pub fn hset<K: AsRef<[u8]>, F: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        field_value: F,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(HsetSpec::new(key_value, field_value, value))
    }

    /// 写入单个 raw Hash field，返回新增 field 数量。
    pub fn hset_bytes<K: AsRef<[u8]>, F: AsRef<[u8]>, V: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
        value: V,
    ) -> Result<u64, RedisError> {
        self.run_spec(HsetBytesSpec::new(key_value, field_value, value))
    }

    /// 读取 Hash 全部 field 与 MessagePack 值，保留 Redis 返回顺序。
    pub fn hgetall<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Vec<(Vec<u8>, T)>, RedisError> {
        self.run_spec(HgetallSpec::new(key_value))
    }

    /// 读取 Hash 全部 field 与 raw 值，保留 Redis 返回顺序。
    pub fn hgetall_bytes<K: AsRef<[u8]>>(&self, key_value: K) -> Result<HashEntries, RedisError> {
        self.run_spec(HgetallBytesSpec::new(key_value))
    }

    /// 删除单个 Hash field 并返回实际删除数量。
    pub fn hdel<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<u64, RedisError> {
        self.run_spec(HashFieldScalarSpec::new("HDEL", key_value, field_value))
    }

    /// 判断 Hash field 是否存在。
    pub fn hexists<K: AsRef<[u8]>, F: AsRef<[u8]>>(
        &self,
        key_value: K,
        field_value: F,
    ) -> Result<bool, RedisError> {
        self.run_spec(HashFieldScalarSpec::new("HEXISTS", key_value, field_value))
    }

    /// 返回 Hash 的 field 数量。
    pub fn hlen<K: AsRef<[u8]>>(&self, key_value: K) -> Result<u64, RedisError> {
        self.run_spec(KeyScalarSpec::new("HLEN", key_value))
    }

    /// 有界批量写入 MessagePack Hash field，返回新增 field 数量。
    pub fn hset_many<I, K, F, T>(&self, key_value: K, entries: I) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = (F, T)>,
        K: AsRef<[u8]>,
        F: AsRef<[u8]>,
        T: Serialize,
    {
        self.run_spec(HsetManySpec::new(key_value, entries))
    }

    /// 有界批量写入 raw Hash field，返回新增 field 数量。
    pub fn hset_many_bytes<I, K, F, V>(&self, key_value: K, entries: I) -> Result<u64, RedisError>
    where
        I: IntoIterator<Item = (F, V)>,
        K: AsRef<[u8]>,
        F: AsRef<[u8]>,
        V: AsRef<[u8]>,
    {
        self.run_spec(HsetManyBytesSpec::new(key_value, entries))
    }

    // =========================================================================
    // TTL、计数器、列表、集合与探活（19 类命令）
    // =========================================================================

    /// 以秒为单位设置 key 的 TTL，返回 key 是否存在。
    pub fn expire<K: AsRef<[u8]>>(&self, key_value: K, ttl: Duration) -> Result<bool, RedisError> {
        self.run_spec(KeyExpireSpec::new(key_value, ttl, false))
    }

    /// 以毫秒为单位设置 key 的 TTL，返回 key 是否存在。
    pub fn pexpire<K: AsRef<[u8]>>(&self, key_value: K, ttl: Duration) -> Result<bool, RedisError> {
        self.run_spec(KeyExpireSpec::new(key_value, ttl, true))
    }

    /// 移除 key 的过期时间，返回是否生效。
    pub fn persist<K: AsRef<[u8]>>(&self, key_value: K) -> Result<bool, RedisError> {
        self.run_spec(KeyScalarSpec::new("PERSIST", key_value))
    }

    /// 返回 key 剩余 TTL 秒数（`-1` 无过期，`-2` 不存在）。
    pub fn ttl<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.run_spec(KeyScalarSpec::new("TTL", key_value))
    }

    /// 返回 key 剩余 TTL 毫秒数（`-1` 无过期，`-2` 不存在）。
    pub fn pttl<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.run_spec(KeyScalarSpec::new("PTTL", key_value))
    }

    /// 将 key 作为 Redis 原生十进制整数加一。
    pub fn incr<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.incr_by(key_value, 1)
    }

    /// 将 key 作为 Redis 原生十进制整数增加指定值。
    pub fn incr_by<K: AsRef<[u8]>>(&self, key_value: K, amount: i64) -> Result<i64, RedisError> {
        self.run_spec(KeyIntSpec::new("INCRBY", key_value, amount))
    }

    /// 将 key 作为 Redis 原生十进制整数减一。
    pub fn decr<K: AsRef<[u8]>>(&self, key_value: K) -> Result<i64, RedisError> {
        self.decr_by(key_value, 1)
    }

    /// 将 key 作为 Redis 原生十进制整数减少指定值。
    pub fn decr_by<K: AsRef<[u8]>>(&self, key_value: K, amount: i64) -> Result<i64, RedisError> {
        self.run_spec(KeyIntSpec::new("DECRBY", key_value, amount))
    }

    /// 从列表左侧压入 MessagePack 值，返回列表新长度。
    pub fn lpush<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("LPUSH", key_value, value))
    }

    /// 从列表右侧压入 MessagePack 值，返回列表新长度。
    pub fn rpush<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("RPUSH", key_value, value))
    }

    /// 从列表左侧弹出一个 MessagePack 值。
    pub fn lpop<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(KeyGetEncodedSpec::new("LPOP", key_value))
    }

    /// 从列表右侧弹出一个 MessagePack 值。
    pub fn rpop<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Option<T>, RedisError> {
        self.run_spec(KeyGetEncodedSpec::new("RPOP", key_value))
    }

    /// 按闭区间读取列表中的 MessagePack 元素。
    pub fn lrange<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
        start: isize,
        stop: isize,
    ) -> Result<Vec<T>, RedisError> {
        self.run_spec(LrangeSpec::new(key_value, start, stop))
    }

    /// 向集合加入 MessagePack 成员，返回新增成员数量。
    pub fn sadd<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("SADD", key_value, value))
    }

    /// 从集合移除 MessagePack 成员，返回实际移除数量。
    pub fn srem<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<u64, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("SREM", key_value, value))
    }

    /// 判断集合是否包含给定 MessagePack 成员。
    pub fn sismember<K: AsRef<[u8]>, T: Serialize>(
        &self,
        key_value: K,
        value: T,
    ) -> Result<bool, RedisError> {
        self.run_spec(KeyEncodedScalarSpec::new("SISMEMBER", key_value, value))
    }

    /// 读取集合全部 MessagePack 成员（不保证返回顺序）。
    pub fn smembers<K: AsRef<[u8]>, T: DeserializeOwned>(
        &self,
        key_value: K,
    ) -> Result<Vec<T>, RedisError> {
        self.run_spec(SmembersSpec::new(key_value))
    }

    /// 发送 `PING` 探活命令并返回服务端响应。
    pub fn ping(&self) -> Result<String, RedisError> {
        self.run_spec(PingSpec)
    }

    // =========================================================================
    // 有界原子 Lua 脚本执行
    // =========================================================================

    /// 同步执行有界原子 Lua 脚本（`EVAL`），单机与 Cluster 后端均使用零重发执行路径
    /// 以防止在途非幂等写脚本被底层静默重发（Cluster 发生运行期槽位迁移时将直接返回
    /// 错误交由调用方决策）。
    ///
    /// 本地校验脚本非空与字节预算、每个 key 与 arg 的单值与累计批量预算，并在 Cluster
    /// 模式下校验所有 `keys` 落在同一 hash slot；响应解码强制深度、集合项数与总字节上限。
    pub fn eval<K, A>(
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
    }

    /// 同步执行只读 Lua 脚本（`EVAL_RO`），要求 Redis 7.0+ 且脚本禁止写命令。
    ///
    /// 复用完整的本地输入预算、Cluster 同槽检查与有界响应解码保护链。
    pub fn eval_ro<K, A>(
        &self,
        script: &str,
        keys: impl IntoIterator<Item = K>,
        args: impl IntoIterator<Item = A>,
    ) -> Result<RedisScriptReply, RedisError>
    where
        K: AsRef<[u8]>,
        A: AsRef<[u8]>,
    {
        self.run_spec(EvalSpec::new(true, script, keys, args))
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
