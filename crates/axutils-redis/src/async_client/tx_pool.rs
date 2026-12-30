//! 异步客户端的有界并发 `MULTI/EXEC` 事务连接池与原子事务执行入口。

use std::sync::{Mutex as StdMutex, PoisonError};

use redis::{AsyncConnectionConfig, aio::MultiplexedConnection, pipe};
use tokio::{runtime::Handle as RuntimeHandle, sync::Semaphore, time::timeout as tokio_timeout};

use super::{AsyncRedisClient, backend::AsyncBackend};
use crate::{error::RedisError, transaction::RedisTransaction};

/// 有界并发异步事务连接池：以 `Semaphore` 限制并发数，以短临界区同步锁复用空闲连接。
pub(super) struct AsyncTransactionPool {
    /// 限制最大并发在途事务数（与 `RedisLimits::pool_size` 一致）。
    permits: Semaphore,
    /// 空闲健康事务连接栈（绝不持锁 `.await`）。
    idle: StdMutex<Vec<MultiplexedConnection>>,
}

impl AsyncTransactionPool {
    /// 构造最大并发度为 `max_size` 的有界异步事务连接池。
    pub(super) fn new(max_size: usize) -> Self {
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

impl AsyncRedisClient {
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
}
