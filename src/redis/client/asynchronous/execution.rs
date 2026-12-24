use std::sync::Arc;

#[cfg(feature = "redis-cluster-async")]
use ::redis::cluster_async::ClusterConnection;
use ::redis::{
    AsyncConnectionConfig, Client as UpstreamClient,
    aio::{ConnectionManager, ConnectionManagerConfig},
};
use tokio::runtime::Handle as RuntimeHandle;

use super::super::super::{
    config::{ASYNC_RECONNECT_MAX_DELAY, ASYNC_RECONNECT_RETRIES},
    error::RedisError,
    lock,
    transaction::RedisTransaction,
};
#[cfg(feature = "redis-cluster-async")]
use super::super::backend::AsyncClusterBackend;
use super::super::backend::{self, AsyncBackend, AsyncSingleBackend, RedisClient};

#[cfg(feature = "tracing")]
use crate::telemetry::redis as redis_trace;

impl RedisClient {
    /// 在当前 Tokio runtime 下按已配置拓扑执行单条异步 Redis 命令。
    pub(super) async fn execute_async<T: ::redis::FromRedisValue>(
        &self,
        command: &::redis::Cmd,
    ) -> Result<T, RedisError> {
        #[cfg(feature = "tracing")]
        let started = std::time::Instant::now();
        #[cfg(feature = "tracing")]
        let backend = if self.inner.config.is_cluster() {
            "cluster"
        } else {
            "single"
        };
        let result = if RuntimeHandle::try_current().is_err() {
            Err(RedisError::RuntimeRequired)
        } else {
            match &self.inner.async_backend {
                AsyncBackend::Single(single) => match self.async_single_connection(single).await {
                    Ok(mut connection) => command
                        .query_async(&mut connection)
                        .await
                        .map_err(|error| RedisError::from_upstream(&error)),
                    Err(error) => Err(error),
                },
                #[cfg(feature = "redis-cluster-async")]
                AsyncBackend::Cluster(cluster) => {
                    match self.async_cluster_connection(cluster).await {
                        Ok(mut connection) => command
                            .query_async(&mut connection)
                            .await
                            .map_err(|error| RedisError::from_upstream(&error)),
                        Err(error) => Err(error),
                    }
                }
                #[cfg(all(feature = "redis-cluster", not(feature = "redis-cluster-async")))]
                AsyncBackend::UnsupportedCluster => Err(RedisError::UnsupportedMode),
                #[cfg(test)]
                AsyncBackend::Fake(backend) => backend.execute(),
            }
        };
        #[cfg(feature = "tracing")]
        redis_trace::record_command("async", backend, &result, false, started);
        result
    }

    /// 异步执行带 token 校验的 Lua 释放锁脚本。
    pub(crate) async fn release_lock_async(
        &self,
        key: &[u8],
        token: &[u8],
    ) -> Result<i64, RedisError> {
        let command = lock::release_command(key, token);
        self.execute_async(&command).await
    }

    /// 异步执行带 token 校验的 Lua 续租脚本。
    pub(crate) async fn renew_lock_async(
        &self,
        key: &[u8],
        token: &[u8],
        ttl_millis: i64,
    ) -> Result<i64, RedisError> {
        let command = lock::renew_command(key, token, ttl_millis);
        self.execute_async(&command).await
    }

    /// 同批普通命令共享一次首连结果，后续命令可重试失败或无锁复用已连接的 manager。
    async fn async_single_connection(
        &self,
        single: &AsyncSingleBackend,
    ) -> Result<ConnectionManager, RedisError> {
        // 仅成功态写入 OnceLock；已就绪时直接无锁克隆，避免常规命令争用异步互斥锁。
        if let Some(connection) = single.ready.get() {
            return Ok(connection.clone());
        }
        // 锁只保护轮次选择。已登记的调用持有旧轮的 Arc，返回失败时无需再修改槽。
        let attempt = {
            let mut current = single.manager.lock().await;
            match current.get() {
                Some(Ok(connection)) => {
                    let _ = single.ready.set(connection.clone());
                    return Ok(connection.clone());
                }
                Some(Err(_)) => *current = Arc::default(),
                None => {}
            }
            Arc::clone(&current)
        };
        // 由等待者驱动握手。初始化者被取消时 OnceCell 允许其他等待者接手；
        // 所有调用取消后，没有独立的首连任务继续重试。
        let result = attempt
            .get_or_init(|| self.connect_single_manager(&single.client))
            .await
            .clone();
        if let Ok(connection) = &result {
            let _ = single.ready.set(connection.clone());
        }
        result
    }

    /// 在本轮初始化者的 future 内按配置建立单机 manager，记录实际握手的结果。
    async fn connect_single_manager(
        &self,
        client: &UpstreamClient,
    ) -> Result<ConnectionManager, RedisError> {
        let config = ConnectionManagerConfig::new()
            .set_number_of_retries(ASYNC_RECONNECT_RETRIES)
            .set_max_delay(ASYNC_RECONNECT_MAX_DELAY)
            .set_connection_timeout(Some(self.inner.config.connection_timeout))
            .set_response_timeout(Some(self.inner.config.response_timeout));
        #[cfg(feature = "tracing")]
        let started = std::time::Instant::now();
        let connection_result = client
            .get_connection_manager_with_config(config)
            .await
            .map_err(|error| RedisError::from_upstream(&error));
        #[cfg(feature = "tracing")]
        match &connection_result {
            Ok(_) => redis_trace::record_connection(
                "connection_manager_init",
                "single",
                "ready",
                None,
                started,
            ),
            Err(error) => redis_trace::record_connection(
                "connection_manager_init",
                "single",
                "error",
                Some(error),
                started,
            ),
        }
        connection_result
    }

    /// 惰性初始化并复用共享异步 Cluster 连接；超时已在 `ClusterClient` 构造时绑定。
    #[cfg(feature = "redis-cluster-async")]
    async fn async_cluster_connection(
        &self,
        cluster: &AsyncClusterBackend,
    ) -> Result<ClusterConnection, RedisError> {
        // 仅成功态写入 OnceLock；建连完成后常规命令免取互斥锁直接克隆共享连接。
        if let Some(connection) = cluster.ready.get() {
            return Ok(connection.clone());
        }
        // 首次连接在槽锁内受有界超时保护地串行建立；取消会释放锁，后续调用仅克隆已建连接。
        let mut guard = cluster.connection.lock().await;
        if let Some(connection) = guard.as_ref() {
            let _ = cluster.ready.set(connection.clone());
            return Ok(connection.clone());
        }
        #[cfg(feature = "tracing")]
        let started = std::time::Instant::now();
        let connection_result = cluster
            .client
            .get_async_connection()
            .await
            .map_err(|error| RedisError::from_upstream(&error));
        #[cfg(feature = "tracing")]
        match &connection_result {
            Ok(_) => {
                redis_trace::record_connection("connection", "cluster", "success", None, started)
            }
            Err(error) => redis_trace::record_connection(
                "connection",
                "cluster",
                "error",
                Some(error),
                started,
            ),
        }
        let connection = connection_result?;
        *guard = Some(connection.clone());
        let _ = cluster.ready.set(connection.clone());
        Ok(connection)
    }

    /// 异步执行单机 MULTI/EXEC 事务。
    ///
    /// 事务 callback 是一次性的同步排队闭包，不接受 async callback，也不会被重放。专用
    /// multiplexed connection 与普通命令分离；future 取消或连接状态不再可靠时该连接会被丢弃。
    /// 已完整读取响应的普通 Redis 服务端命令错误不会淘汰健康连接。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use axutils::redis::{RedisClient, RedisError, RedisTransaction};
    ///
    /// let _ = RedisClient::transaction_async::<fn(&mut RedisTransaction) -> Result<(), RedisError>>;
    /// ```
    pub async fn transaction_async<F>(&self, callback: F) -> Result<(), RedisError>
    where
        F: FnOnce(&mut RedisTransaction) -> Result<(), RedisError>,
    {
        // 先校验单机模式，在 runtime 检查和 callback 之前拒绝 Cluster 等不支持事务的模式。
        #[cfg(all(not(test), not(feature = "redis-cluster")))]
        let AsyncBackend::Single(single) = &self.inner.async_backend;
        #[cfg(any(test, feature = "redis-cluster"))]
        let AsyncBackend::Single(single) = &self.inner.async_backend else {
            return Err(RedisError::UnsupportedMode);
        };
        if RuntimeHandle::try_current().is_err() {
            return Err(RedisError::RuntimeRequired);
        }
        let mut transaction = RedisTransaction::new(&self.inner.config);
        callback(&mut transaction)?;
        if transaction.is_empty() {
            return Ok(());
        }

        // 单把互斥锁同时串行化事务并保护缓存槽；取出后再 await，中途取消会直接丢弃旧连接。
        let mut guard = single.transaction.lock().await;
        let mut connection = match guard.take() {
            Some(connection) => connection,
            None => {
                let config = AsyncConnectionConfig::new()
                    .set_connection_timeout(Some(self.inner.config.connection_timeout))
                    .set_response_timeout(Some(self.inner.config.response_timeout));
                single
                    .client
                    .get_multiplexed_async_connection_with_config(&config)
                    .await
                    .map_err(|error| RedisError::from_upstream(&error))?
            }
        };
        let mut pipeline = ::redis::pipe();
        pipeline.atomic();
        for command in transaction.into_commands() {
            pipeline.add_command(command);
        }
        match pipeline.exec_async(&mut connection).await {
            Ok(()) => {
                *guard = Some(connection);
                Ok(())
            }
            Err(error) => {
                // MultiplexedConnection 没有主动 `is_open` 探针：完整的服务端错误可保留连接，
                // 连接/协议/网络/超时错误则丢弃连接，避免污染下一笔事务。
                if !backend::should_discard_multiplexed_transaction_connection(&error) {
                    *guard = Some(connection);
                }
                Err(RedisError::transaction_failure(error))
            }
        }
    }
}
