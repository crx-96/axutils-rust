//! 正交同步 Redis 客户端 [`RedisClient`]（需要 `sync` feature）。
//!
//! 内部采用自研零后台线程 [`crate::pool::SyncPool`]（锁外建连 + checkout 惰性淘汰），彻底移除 `r2d2`；
//! 全部 50 类命令均复用 [`crate::commands::CommandSpec`]，与异步客户端共享同一份校验、
//! 同槽检查与解码实现，且无任何 `_sync`/`_async` 冗余后缀。

mod backend;
mod collection_impl;
mod commands_impl;

use std::{fmt, sync::Arc};

use redis::{Cmd, ConnectionLike, FromRedisValue, pipe};

use self::backend::{RedisClientInner, SyncBackend, build_backend};
use crate::{
    commands::{CommandSpec, PreparedCommand},
    config::RedisConfig,
    error::RedisError,
    lock,
    script::{EvalSpec, RedisScriptReply},
    transaction::RedisTransaction,
};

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
        let backend = build_backend(&config)?;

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
    pub(super) fn run_spec<S: CommandSpec>(&self, spec: S) -> Result<S::Output, RedisError> {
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

    /// 供 [`crate::lock::RedisLockGuard`] 执行带 token 校验的 Lua 释放脚本。
    pub(crate) fn release_lock_sync(&self, key: &[u8], token: &[u8]) -> Result<i64, RedisError> {
        let command = lock::release_command(key, token);
        self.execute_sync(&command)
    }

    /// 供 [`crate::lock::RedisLockGuard`] 执行带 token 校验的 Lua 续租脚本。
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
    // 有界原子 Lua 脚本执行
    // =========================================================================

    /// 同步执行有界原子 Lua 脚本（`EVAL`），单机与 Cluster 后端均使用零重发执行路径
    /// 以防止在途非幂等写脚本被底层静默重发（Cluster 发生运行期槽位迁移时将直接返回
    /// 错误交由调用方决策）。
    ///
    /// # 预算叠加口径（与 [`RedisConfig`] 上限联动）
    ///
    /// 本地校验与响应解码严格执行以下叠加预算，调用方应为含多参数或多元素数组返回的
    /// Lua 脚本预留合理余量（避免因极小 `max_batch_items` 或 `max_value_bytes == max_response_bytes`
    /// 导致合法脚本被拒绝）：
    /// - **脚本长度**：非空且 `script.len() <= max_value_bytes`（超限返回 `ValueTooLarge`）；
    /// - **单键/单参预算**：每个 `key` 满足 `1..=max_key_bytes`，每个 `arg` 满足
    ///   `arg.len() <= max_value_bytes`（Cluster 下要求全部 `keys` 同属单一 hash slot）；
    /// - **批量项数叠加**：`keys.len() + args.len() <= max_batch_items`（`keys` 与 `args`
    ///   共同计数，超限返回 `ValueTooLarge { limit: max_batch_items }`）；
    /// - **批量字节叠加**：`sum(key.len()) + sum(arg.len()) <= max_batch_bytes`（超限返回
    ///   `ValueTooLarge { limit: max_batch_bytes }`）；
    /// - **响应预算叠加**：[`RedisScriptReply`] 内单个标量 `<= max_value_bytes`，全部标量
    ///   累计字节 `sum(reply_scalars) <= max_response_bytes`（超限返回 `ResponseTooLarge`），
    ///   数组嵌套 `<= 16` 层且跨层累计项数 `<= max_collection_items`。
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
    /// 复用与 [`Self::eval`] 完全一致的本地输入预算叠加口径（`script.len() <= max_value_bytes`、
    /// `keys.len() + args.len() <= max_batch_items`、`sum(key) + sum(arg) <= max_batch_bytes`）、
    /// Cluster 同槽检查与有界响应解码保护链（`sum(reply_scalars) <= max_response_bytes`、
    /// 数组嵌套 `<= 16` 层、累计项数 `<= max_collection_items`）。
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
