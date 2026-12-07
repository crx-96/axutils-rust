//! Redis 单键租约锁。

#[cfg(feature = "redis-async")]
mod asynchronous;
mod common;
mod sync;
#[cfg(test)]
mod tests;

#[cfg(feature = "redis-async")]
pub use asynchronous::RedisAsyncLockGuard;
pub use sync::RedisLockGuard;

#[cfg(test)]
use common::{
    RELEASE_SCRIPT, RENEW_SCRIPT, finish_release, finish_renew, script_result, token_with_rng,
};
pub(crate) use common::{acquire_command, lock_ttl, release_command, renew_command, token};
