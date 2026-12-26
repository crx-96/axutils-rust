//! HTTP 请求合并模式（[`DeduplicationMode`]）与有界完成缓存策略（[`DeduplicationPolicy`]）。

use std::time::Duration;

use crate::error::HttpError;

/// single-flight 请求合并与完成缓存模式。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum DeduplicationMode {
    /// 禁用请求去重与完成缓存。
    Disabled,
    /// 仅合并当前在途的相同请求，不保留完成后缓存。
    InFlight,
    /// 合并在途请求，并对可缓存的成功响应保留显式 TTL 有界完成缓存。
    WithCompletedTtl,
}

/// HTTP 请求去重与短期完成缓存策略。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DeduplicationPolicy {
    /// 当前启用的合并模式。
    mode: DeduplicationMode,
    /// 完成缓存 TTL；仅 `WithCompletedTtl` 模式有效，范围 `(0, 1h]`。
    ttl: Duration,
    /// 允许同时追踪的最大在途请求键总数（跨全部 16 分片），范围 `1..=4096`。
    max_inflight_keys: usize,
    /// 完成缓存允许的最大条目数，范围 `1..=1024`。
    max_completed_entries: usize,
    /// 完成缓存允许占用的响应体总字节上限，范围 `1..=64 MiB`。
    max_cached_body_bytes: usize,
}

impl Default for DeduplicationPolicy {
    /// 默认仅启用在途安全请求合并（上限 1024 键），不开启完成缓存。
    fn default() -> Self {
        Self {
            mode: DeduplicationMode::InFlight,
            ttl: Duration::ZERO,
            max_inflight_keys: 1024,
            max_completed_entries: 128,
            max_cached_body_bytes: 8 * 1024 * 1024,
        }
    }
}

impl DeduplicationPolicy {
    /// 创建禁用去重与完成缓存的策略。
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            mode: DeduplicationMode::Disabled,
            ttl: Duration::ZERO,
            max_inflight_keys: 1024,
            max_completed_entries: 128,
            max_cached_body_bytes: 8 * 1024 * 1024,
        }
    }

    /// 创建仅合并在途请求的策略。
    ///
    /// # Errors
    ///
    /// `max_inflight_keys` 不在 `1..=4096` 时返回 `HttpError::InvalidConfig { field: "max_inflight_keys" }`。
    pub fn in_flight(max_inflight_keys: usize) -> Result<Self, HttpError> {
        validate_key_limit(max_inflight_keys)?;
        Ok(Self {
            mode: DeduplicationMode::InFlight,
            max_inflight_keys,
            ..Self::default()
        })
    }

    /// 创建同时启用在途合并与显式 TTL 完成缓存的策略。
    ///
    /// # Errors
    ///
    /// 任一容量或 TTL 预算越界时返回对应的 [`HttpError::InvalidConfig`]。
    pub fn with_completed_ttl(
        ttl: Duration,
        max_inflight_keys: usize,
        max_completed_entries: usize,
        max_cached_body_bytes: usize,
    ) -> Result<Self, HttpError> {
        validate_key_limit(max_inflight_keys)?;
        if ttl.is_zero() || ttl > Duration::from_secs(60 * 60) {
            return Err(HttpError::InvalidConfig {
                field: "deduplication_ttl",
            });
        }
        if !(1..=1024).contains(&max_completed_entries) {
            return Err(HttpError::InvalidConfig {
                field: "max_completed_entries",
            });
        }
        if !(1..=64 * 1024 * 1024).contains(&max_cached_body_bytes) {
            return Err(HttpError::InvalidConfig {
                field: "max_cached_body_bytes",
            });
        }
        Ok(Self {
            mode: DeduplicationMode::WithCompletedTtl,
            ttl,
            max_inflight_keys,
            max_completed_entries,
            max_cached_body_bytes,
        })
    }

    /// 返回当前去重模式。
    #[must_use]
    pub const fn mode(self) -> DeduplicationMode {
        self.mode
    }

    /// 返回完成缓存 TTL（仅 `WithCompletedTtl` 有效）。
    #[must_use]
    pub const fn ttl(self) -> Duration {
        self.ttl
    }

    /// 返回允许同时追踪的最大在途请求键数量。
    #[must_use]
    pub const fn max_inflight_keys(self) -> usize {
        self.max_inflight_keys
    }

    /// 返回完成缓存允许的最大条目数。
    #[must_use]
    pub const fn max_completed_entries(self) -> usize {
        self.max_completed_entries
    }

    /// 返回完成缓存允许占用的响应体总字节上限。
    #[must_use]
    pub const fn max_cached_body_bytes(self) -> usize {
        self.max_cached_body_bytes
    }

    /// 返回是否启用了请求去重。
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        !matches!(self.mode, DeduplicationMode::Disabled)
    }

    /// 返回是否启用了成功响应完成缓存。
    #[must_use]
    pub const fn cache_enabled(self) -> bool {
        matches!(self.mode, DeduplicationMode::WithCompletedTtl)
    }
}

/// 校验在途键全局容量位于 `1..=4096`。
fn validate_key_limit(value: usize) -> Result<(), HttpError> {
    if !(1..=4096).contains(&value) {
        return Err(HttpError::InvalidConfig {
            field: "max_inflight_keys",
        });
    }
    Ok(())
}
