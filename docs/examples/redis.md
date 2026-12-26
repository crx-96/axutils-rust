# Redis 客户端与租约锁 (`axutils::redis`)

`axutils::redis` 将同步与异步客户端拆分为正交独立类型（彻底移除 `r2d2` 与 `_async` 方法后缀）：
- 同步：`redis-sync` feature 导出 `RedisClient`（自研零后台线程有界同步池）；
- 异步：`redis-async` feature 导出 `AsyncRedisClient`（锁外单飞握手 + 有界并发事务池）；
- 可选：`redis-cluster`、`redis-cluster-async`、`redis-invalidation`。

## 同步客户端配置与全局槽位

<!-- axutils-example: features=[redis-sync] -->
```rust
use std::time::Duration;

use axutils::redis::{RedisClient, RedisConfig, RedisError};

fn build_sync_client(url: &str) -> Result<RedisClient, RedisError> {
    let config = RedisConfig::single(url)?
        .with_pool_size(8)?
        .with_connection_timeout(Duration::from_secs(3))?
        .with_response_timeout(Duration::from_secs(5))?;
    RedisClient::new(config)
}

fn main() {
    let _constructor: fn(&str) -> Result<RedisClient, RedisError> = build_sync_client;
}
```

## 异步客户端配置（无 `_async` 后缀）

<!-- axutils-example: features=[redis-async] -->
```rust
use std::time::Duration;

use axutils::redis::{AsyncRedisClient, RedisConfig, RedisError};

fn build_async_client(url: &str) -> Result<AsyncRedisClient, RedisError> {
    let config = RedisConfig::single(url)?
        .with_pool_size(16)?
        .with_response_timeout(Duration::from_secs(5))?;
    AsyncRedisClient::new(config)
}

fn main() {
    let _constructor: fn(&str) -> Result<AsyncRedisClient, RedisError> = build_async_client;
}
```
