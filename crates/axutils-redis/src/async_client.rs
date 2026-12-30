//! 正交异步 Redis 客户端 [`AsyncRedisClient`]（需要 `async` feature）。
//!
//! 核心架构特性：
//! - 单机与异步 Cluster 统一通过锁外 `SingleFlightSlot` 完成首连单飞握手：绝不持锁 `.await`，
//!   并发首连共享同一握手轮次，Leader 取消时由等待者无缝接手，失败后下一轮自动重置重试，
//!   成功后写入无锁 `OnceLock` 快路径；
//! - 单机异步 `MULTI/EXEC` 事务升级为 `Semaphore` + 短锁空闲栈 `AsyncTransactionPool`，
//!   支持最多 `pool_size` 笔并发事务并在超时、取消或传输错误时安全回收并发槽位与淘汰受损连接；
//! - 全部 50 类命令复用 [`crate::commands::CommandSpec`]，彻底消除 `_async` 后缀与逻辑重复。

mod backend;
mod collection_impl;
mod commands_impl;
mod tx_pool;

use std::{fmt, future::Future, sync::Arc};

use redis::{Cmd, FromRedisValue};

use self::backend::{AsyncRedisClientInner, build_backend};
use crate::{
    commands::{CommandSpec, PreparedCommand},
    config::{RedisConfig, RedisLimits},
    error::RedisError,
    lock,
    script::{EvalSpec, RedisScriptReply},
};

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
        let backend = build_backend(&config)?;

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
    pub(super) fn run_spec<'a, S: CommandSpec>(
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

    /// 供 [`crate::lock::RedisAsyncLockGuard`] 执行带 token 校验的异步 Lua 释放脚本。
    pub(crate) async fn release_lock_async(
        &self,
        key: &[u8],
        token: &[u8],
    ) -> Result<i64, RedisError> {
        let command = lock::release_command(key, token);
        self.execute_async(&command).await
    }

    /// 供 [`crate::lock::RedisAsyncLockGuard`] 执行带 token 校验的异步 Lua 续租脚本。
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
    // 有界原子 Lua 脚本执行
    // =========================================================================

    /// 异步执行有界原子 Lua 脚本（`EVAL`），单机与 Cluster 后端均使用独立零重发连接
    /// 槽位（`retries = 0`）以防止在途非幂等写脚本被底层静默重发（Cluster 发生运行期
    /// 槽位迁移时将直接返回错误交由调用方决策）。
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
    /// 复用与 [`Self::eval`] 完全一致的本地输入预算叠加口径（`script.len() <= max_value_bytes`、
    /// `keys.len() + args.len() <= max_batch_items`、`sum(key) + sum(arg) <= max_batch_bytes`）、
    /// Cluster 同槽检查与有界响应解码保护链（`sum(reply_scalars) <= max_response_bytes`、
    /// 数组嵌套 `<= 16` 层、累计项数 `<= max_collection_items`）。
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
