//! Redis 单键租约锁：基于 `getrandom` 32 字节 CSPRNG token 与单键 Lua `EVAL` 安全释放/续租。
//!
//! 同步锁守卫 [`RedisLockGuard`] 与异步锁守卫 [`RedisAsyncLockGuard`] 均不实现 `Clone`/`Copy`，
//! 不在 `Debug` 中暴露键名或 token，且 `Drop` 不执行隐式网络 I/O（由租约 TTL 作为最终兜底）。

#[cfg(any(feature = "sync", feature = "async"))]
use std::fmt;
use std::time::Duration;

use redis::{Cmd, cmd as redis_cmd};

#[cfg(feature = "async")]
use crate::async_client::AsyncRedisClient;
use crate::error::{RedisError, RedisTransportErrorKind};
#[cfg(feature = "sync")]
use crate::sync_client::RedisClient;

/// 锁所有者 token 的固定字节长度（32 字节 / 256 位熵），由操作系统 CSPRNG 生成。
pub(crate) const TOKEN_BYTES: usize = 32;

/// 单次租约或续租允许的最大 TTL（24 小时），限制未显式释放时的远端锁残留时长。
const MAX_LOCK_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// 仅当键值与当前 token 完全匹配时删除锁，防止过期后误删其他持有者的锁。
const RELEASE_SCRIPT: &str = r#"if redis.call("GET", KEYS[1]) == ARGV[1] then
    return redis.call("DEL", KEYS[1])
end
return 0"#;

/// 仅当键值与当前 token 完全匹配时原子刷新毫秒级 TTL。
const RENEW_SCRIPT: &str = r#"if redis.call("GET", KEYS[1]) == ARGV[1] then
    return redis.call("PEXPIRE", KEYS[1], ARGV[2])
end
return 0"#;

/// 校验锁 TTL 落在 `(0, 24 h]` 并向上取整为毫秒整数与有效 [`Duration`]。
pub(crate) fn lock_ttl(ttl: Duration) -> Result<(i64, Duration), RedisError> {
    if ttl.is_zero() || ttl > MAX_LOCK_TTL {
        return Err(RedisError::invalid_config("ttl"));
    }
    let millis = ttl.as_nanos().div_ceil(1_000_000) as u64;
    Ok((millis as i64, Duration::from_millis(millis)))
}

/// 从操作系统 CSPRNG（[`getrandom::fill`]）生成 32 字节不可预测所有者 token。
pub(crate) fn generate_token() -> Result<[u8; TOKEN_BYTES], RedisError> {
    let mut token = [0_u8; TOKEN_BYTES];
    getrandom::fill(&mut token)
        .map_err(|_| RedisError::Transport(RedisTransportErrorKind::Other))?;
    Ok(token)
}

/// 装配带 token 校验的 Lua `EVAL` 释放锁命令。
pub(crate) fn release_command(key: &[u8], token: &[u8]) -> Cmd {
    let mut command = redis_cmd("EVAL");
    command.arg(RELEASE_SCRIPT).arg(1).arg(key).arg(token);
    command
}

/// 装配带 token 校验的 Lua `EVAL` 续租命令。
pub(crate) fn renew_command(key: &[u8], token: &[u8], ttl_millis: i64) -> Cmd {
    let mut command = redis_cmd("EVAL");
    command
        .arg(RENEW_SCRIPT)
        .arg(1)
        .arg(key)
        .arg(token)
        .arg(ttl_millis);
    command
}

/// 仅接受 Lua 脚本约定的 `0`/`1` 返回值，其他整数一律按协议错误处理。
fn script_result(value: i64) -> Result<bool, RedisError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(RedisError::Transport(RedisTransportErrorKind::Protocol)),
    }
}

/// 处理释放脚本响应：仅在获得明确 `0`/`1` 响应后置为非活动，传输失败保持活动以支持重试。
fn finish_release(active: &mut bool, result: Result<i64, RedisError>) -> Result<bool, RedisError> {
    let released = script_result(result?)?;
    *active = false;
    Ok(released)
}

/// 处理续租脚本响应：续租成功刷新本地有效 TTL，明确失去所有权则置为非活动。
fn finish_renew(
    active: &mut bool,
    ttl: &mut Duration,
    effective_ttl: Duration,
    result: Result<i64, RedisError>,
) -> Result<bool, RedisError> {
    let renewed = script_result(result?)?;
    if renewed {
        *ttl = effective_ttl;
    } else {
        *active = false;
    }
    Ok(renewed)
}

/// 同步 Redis 单键租约锁 guard。
///
/// 不实现 `Clone`/`Copy`，内部键名与 32 字节 CSPRNG token 不会通过公共 API 或 `Debug` 暴露。
/// 正常路径必须显式调用 [`Self::release`]；`Drop` 不访问网络，未显式释放的锁依靠有效 TTL 到期。
#[cfg(feature = "sync")]
#[cfg_attr(docsrs, doc(cfg(feature = "sync")))]
pub struct RedisLockGuard {
    /// 获取租约的共享同步客户端，仅用于显式释放与续租。
    client: RedisClient,
    /// 锁键字节（脱敏不外露）。
    key: Vec<u8>,
    /// 32 字节不可预测所有者 token。
    token: [u8; TOKEN_BYTES],
    /// 获取或最近一次成功续租确认的有效 TTL。
    ttl: Duration,
    /// 本地尚未确认释放或失去所有权。
    active: bool,
}

#[cfg(feature = "sync")]
impl RedisLockGuard {
    /// 接管成功获取租约后的同步客户端、键、token 与有效 TTL。
    pub(crate) fn new(
        client: RedisClient,
        key: Vec<u8>,
        token: [u8; TOKEN_BYTES],
        ttl: Duration,
    ) -> Self {
        Self {
            client,
            key,
            token,
            ttl,
            active: true,
        }
    }

    /// 返回当前本地记录的有效租约 TTL（不代表剩余时间）。
    pub const fn ttl(&self) -> Duration {
        self.ttl
    }

    /// 返回本地是否仍处于活动状态（不代表远端锁未过期）。
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// 使用当前 guard 的 token 原子释放锁。
    ///
    /// 返回 `Ok(true)` 表示已删除当前 token 持有的锁；`Ok(false)` 表示锁已过期、
    /// 已由其他持有者接管或 guard 已释放；传输错误保持活动状态以便调用方重试。
    pub fn release(&mut self) -> Result<bool, RedisError> {
        if !self.active {
            return Ok(false);
        }
        let result = self.client.release_lock_sync(&self.key, &self.token);
        finish_release(&mut self.active, result)
    }

    /// 在当前 token 仍持有锁时原子刷新 TTL（范围为 `(0, 24 h]`）。
    pub fn renew(&mut self, ttl: Duration) -> Result<bool, RedisError> {
        let (ttl_millis, effective_ttl) = lock_ttl(ttl)?;
        if !self.active {
            return Ok(false);
        }
        let result = self
            .client
            .renew_lock_sync(&self.key, &self.token, ttl_millis);
        finish_renew(&mut self.active, &mut self.ttl, effective_ttl, result)
    }
}

#[cfg(feature = "sync")]
impl Drop for RedisLockGuard {
    /// 不执行网络 I/O；未显式释放的远端锁依靠有效 TTL 到期。
    fn drop(&mut self) {}
}

#[cfg(feature = "sync")]
impl fmt::Debug for RedisLockGuard {
    /// 仅输出有效 TTL 与本地活动标记，不泄露 key、token 或客户端配置。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RedisLockGuard")
            .field("ttl", &self.ttl)
            .field("active", &self.active)
            .finish()
    }
}

/// 异步 Redis 单键租约锁 guard。
///
/// 不实现 `Clone`/`Copy`，内部键名与 32 字节 CSPRNG token 不会通过公共 API 或 `Debug` 暴露。
/// 正常路径必须显式 `await` [`Self::release`]；`Drop` 不发网络请求也不派生后台任务，
/// 取消或异常退出依赖有效 TTL 兜底。
#[cfg(feature = "async")]
#[cfg_attr(docsrs, doc(cfg(feature = "async")))]
pub struct RedisAsyncLockGuard {
    /// 获取租约的共享异步客户端，仅用于显式释放与续租。
    client: AsyncRedisClient,
    /// 锁键字节（脱敏不外露）。
    key: Vec<u8>,
    /// 32 字节不可预测所有者 token。
    token: [u8; TOKEN_BYTES],
    /// 获取或最近一次成功续租确认的有效 TTL。
    ttl: Duration,
    /// 本地尚未确认释放或失去所有权。
    active: bool,
}

#[cfg(feature = "async")]
impl RedisAsyncLockGuard {
    /// 接管成功获取租约后的异步客户端、键、token 与有效 TTL。
    pub(crate) fn new(
        client: AsyncRedisClient,
        key: Vec<u8>,
        token: [u8; TOKEN_BYTES],
        ttl: Duration,
    ) -> Self {
        Self {
            client,
            key,
            token,
            ttl,
            active: true,
        }
    }

    /// 返回当前本地记录的有效租约 TTL（不代表剩余时间）。
    pub const fn ttl(&self) -> Duration {
        self.ttl
    }

    /// 返回本地是否仍处于活动状态（不代表远端锁未过期）。
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// 使用当前 guard 的 token 原子释放锁。
    pub async fn release(&mut self) -> Result<bool, RedisError> {
        if !self.active {
            return Ok(false);
        }
        let result = self.client.release_lock_async(&self.key, &self.token).await;
        finish_release(&mut self.active, result)
    }

    /// 在当前 token 仍持有锁时原子刷新 TTL（范围为 `(0, 24 h]`）。
    pub async fn renew(&mut self, ttl: Duration) -> Result<bool, RedisError> {
        let (ttl_millis, effective_ttl) = lock_ttl(ttl)?;
        if !self.active {
            return Ok(false);
        }
        let result = self
            .client
            .renew_lock_async(&self.key, &self.token, ttl_millis)
            .await;
        finish_renew(&mut self.active, &mut self.ttl, effective_ttl, result)
    }
}

#[cfg(feature = "async")]
impl Drop for RedisAsyncLockGuard {
    /// 不执行网络 I/O 或派生后台任务；未显式释放的远端锁依靠有效 TTL 到期。
    fn drop(&mut self) {}
}

#[cfg(feature = "async")]
impl fmt::Debug for RedisAsyncLockGuard {
    /// 仅输出有效 TTL 与本地活动标记，不泄露 key、token 或客户端配置。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RedisAsyncLockGuard")
            .field("ttl", &self.ttl)
            .field("active", &self.active)
            .finish()
    }
}
