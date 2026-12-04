#![cfg(feature = "redis-cluster-async")]

use axutils::redis::RedisConfig;
use axutils::utils::RedisUtils;
use std::time::Duration;

#[path = "support/redis_server.rs"]
mod redis_server;
use redis_server::{test_config, RedisTestServer};

#[tokio::test]
async fn async_cluster_init_checks_connectivity_before_installing_the_global_client() {
    // 单机握手后由 PING 返回服务端错误，Cluster 路径返回不可用错误，避免单机
    // ConnectionManager 在握手阶段触发 6 轮指数退避重连。
    let unavailable = RedisTestServer::start(|command| {
        if command[0] == "PING" {
            Some(b"-ERR test unavailable\r\n")
        } else {
            Some(b"+OK\r\n")
        }
    });
    let url = format!("redis://{}/0", unavailable.address);
    assert!(RedisUtils::init_async(test_config(&url)).await.is_err());
    assert!(!RedisUtils::is_initialized());
    let unavailable_cluster = RedisConfig::cluster([url])
        .unwrap()
        .with_connection_timeout(Duration::from_millis(100))
        .unwrap()
        .with_response_timeout(Duration::from_millis(100))
        .unwrap();
    assert!(RedisUtils::init_async(unavailable_cluster).await.is_err());
    assert!(!RedisUtils::is_initialized());

    let server = RedisTestServer::start(|command| {
        Some(if command[0] == "PING" {
            b"+PONG\r\n"
        } else {
            b"+OK\r\n"
        })
    });
    let config = RedisConfig::cluster([format!("redis://{}/0", server.address)])
        .unwrap()
        .with_pool_size(1)
        .unwrap()
        .with_connection_timeout(Duration::from_secs(1))
        .unwrap()
        .with_response_timeout(Duration::from_secs(1))
        .unwrap();
    RedisUtils::init_async(config)
        .await
        .expect("Cluster 异步探测成功后初始化");
    assert!(RedisUtils::is_initialized());
    {
        let commands = server.commands.lock().unwrap();
        assert!(commands.iter().any(|name| name == "CLUSTER"));
        assert!(commands.iter().any(|name| name == "PING"));
    }
    assert_eq!(
        RedisUtils::client().unwrap().ping_async().await.unwrap(),
        "PONG"
    );
}
