//! 零堆分配 `Copy` 重试策略（[`RetryPolicy`]）、64 字节状态码位图（[`StatusBitmap`]）与指数退避 Jitter。

use std::{
    collections::hash_map::RandomState,
    fmt,
    hash::{BuildHasher, Hasher},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use crate::error::HttpError;
#[cfg(any(feature = "sync", feature = "async"))]
use crate::method::HttpMethod;

/// 允许配置的最大总网络尝试次数（包含首次发送）。
const MAX_ATTEMPTS: u32 = 16;
/// 单次重试退避允许的最大时长（60 秒）。
const MAX_DELAY: Duration = Duration::from_secs(60);
/// 默认 Jitter 抖动千分比（200‰ = 20%，退避落在 `[0.8 * nominal, nominal]`，防重试惊群）。
const DEFAULT_JITTER_PERMILLE: u16 = 200;
/// 覆盖 100..=599 状态码所需的最低基准偏移。
const STATUS_OFFSET: u16 = 100;
/// 状态码有效上界（含）。
const STATUS_MAX: u16 = 599;

/// 进程级单调熵混合计数器，与每调用 `RandomState` 组合实现零外部依赖、无锁的 Jitter 伪随机源。
static JITTER_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 固定 64 字节（512 位）HTTP 状态码位图，完整覆盖 `100..=599` 且实现 [`Copy`]。
///
/// 相比 `Vec<u16>`，[`StatusBitmap`] 查询为 O(1) 位运算、零堆分配，并使 [`RetryPolicy`]
/// 成为廉价可拷贝值类型。
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub struct StatusBitmap([u64; 8]);

impl StatusBitmap {
    /// 创建不含任何状态码的空位图。
    #[must_use]
    pub const fn empty() -> Self {
        Self([0; 8])
    }

    /// 创建包含默认可重试临时错误状态码（408/425/429/500/502/503/504）的位图。
    #[must_use]
    pub const fn default_retryable() -> Self {
        let mut bitmap = Self::empty();
        bitmap.set_unchecked(408, true);
        bitmap.set_unchecked(425, true);
        bitmap.set_unchecked(429, true);
        bitmap.set_unchecked(500, true);
        bitmap.set_unchecked(502, true);
        bitmap.set_unchecked(503, true);
        bitmap.set_unchecked(504, true);
        bitmap
    }

    /// 启用或禁用指定 HTTP 状态码（仅接受 `100..=599`）。
    ///
    /// # Errors
    ///
    /// 状态码超出 `100..=599` 范围时返回 `HttpError::InvalidConfig { field: "retry_status" }`。
    pub fn set(&mut self, status: u16, enabled: bool) -> Result<(), HttpError> {
        if !(STATUS_OFFSET..=STATUS_MAX).contains(&status) {
            return Err(HttpError::InvalidConfig {
                field: "retry_status",
            });
        }
        self.set_unchecked(status, enabled);
        Ok(())
    }

    /// O(1) 判断指定状态码是否已启用；超出 `100..=599` 恒返回 `false`。
    #[must_use]
    pub const fn contains(self, status: u16) -> bool {
        if status < STATUS_OFFSET || status > STATUS_MAX {
            return false;
        }
        let bit_index = (status - STATUS_OFFSET) as usize;
        let word = bit_index / 64;
        let bit = bit_index % 64;
        (self.0[word] & (1u64 << bit)) != 0
    }

    /// 按升序零分配遍历所有已启用的 HTTP 状态码。
    pub fn iter(self) -> impl Iterator<Item = u16> {
        StatusBitmapIter {
            words: self.0,
            word_index: 0,
        }
    }

    /// 内部无边界检查置位函数，供已校验范围或常量构造调用。
    const fn set_unchecked(&mut self, status: u16, enabled: bool) {
        let bit_index = (status - STATUS_OFFSET) as usize;
        let word = bit_index / 64;
        let bit = bit_index % 64;
        if enabled {
            self.0[word] |= 1u64 << bit;
        } else {
            self.0[word] &= !(1u64 << bit);
        }
    }
}

impl Default for StatusBitmap {
    /// 默认等价于 [`Self::default_retryable`]。
    fn default() -> Self {
        Self::default_retryable()
    }
}

impl fmt::Debug for StatusBitmap {
    /// 以升序状态码列表形式输出位图内容，便于诊断与测试。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_list().entries(self.iter()).finish()
    }
}

/// 按升序提取 [`StatusBitmap`] 中所有置位状态码的零分配迭代器。
struct StatusBitmapIter {
    /// 剩余未消费的位图副本。
    words: [u64; 8],
    /// 当前正在扫描的 64 位字索引。
    word_index: usize,
}

impl Iterator for StatusBitmapIter {
    type Item = u16;

    /// 利用 `trailing_zeros` 跳过空位，单次 O(1) 返回下一个置位状态码。
    fn next(&mut self) -> Option<Self::Item> {
        while self.word_index < self.words.len() {
            let word = self.words[self.word_index];
            if word != 0 {
                let tz = word.trailing_zeros() as usize;
                // 清除最低有效置位比特。
                self.words[self.word_index] = word & (word - 1);
                let status = STATUS_OFFSET + (self.word_index * 64 + tz) as u16;
                if status <= STATUS_MAX {
                    return Some(status);
                }
            }
            self.word_index += 1;
        }
        None
    }
}

/// 零堆分配 [`Copy`] HTTP 重试策略，支持指数退避与有界 Jitter。
///
/// # 次数语义正名
///
/// - [`Self::max_attempts`] / [`Self::with_max_attempts`]：包含首次发送在内的**总网络尝试次数**
///   （默认 `3`，范围 `1..=16`；设为 `1` 表示仅发首次请求、禁用重试）。
/// - [`Self::max_retries`] / [`Self::with_max_retries`]：首次发送**之外**的**额外重试次数**
///   （默认 `2`，范围 `0..=15`；设为 `0` 表示禁用重试，始终满足 `max_attempts == max_retries + 1`）。
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use axutils_http::{HttpError, RetryPolicy};
///
/// let policy = RetryPolicy::new()
///     .with_max_retries(2)?
///     .with_backoff(Duration::from_millis(50), Duration::from_secs(1))?
///     .with_jitter_ratio(0.25)?;
/// assert_eq!(policy.max_retries(), 2);
/// assert_eq!(policy.max_attempts(), 3);
/// # Ok::<(), HttpError>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RetryPolicy {
    /// 包含首次发送的总网络尝试次数，范围 `1..=16`。
    max_attempts: u32,
    /// 首次重试前的基准退避时长，后续按 2 的幂增长。
    base_delay: Duration,
    /// 单次退避封顶时长，上限 60 秒。
    max_delay: Duration,
    /// 向下抖动千分比（`0..=1000`）；`0` 关闭抖动，`1000` 为 Full Jitter。
    jitter_ratio_permille: u16,
    /// 64 字节固定位图表示的可重试 HTTP 状态码集合。
    statuses: StatusBitmap,
    /// 是否允许对 GET/HEAD/OPTIONS 之外的非安全方法执行自动重试，默认 `false`。
    allow_non_idempotent: bool,
}

impl Default for RetryPolicy {
    /// 默认最多 3 次总尝试（2 次重试）、100ms~2s 指数退避、20% 有界 Jitter、仅重试安全方法。
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(2),
            jitter_ratio_permille: DEFAULT_JITTER_PERMILLE,
            statuses: StatusBitmap::default_retryable(),
            allow_non_idempotent: false,
        }
    }
}

impl RetryPolicy {
    /// 创建默认重试策略。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_attempts: 3,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(2),
            jitter_ratio_permille: DEFAULT_JITTER_PERMILLE,
            statuses: StatusBitmap::default_retryable(),
            allow_non_idempotent: false,
        }
    }

    /// 创建禁用自动重试的策略（等价于 `max_attempts = 1` / `max_retries = 0`）。
    #[must_use]
    pub const fn disabled() -> Self {
        let mut policy = Self::new();
        policy.max_attempts = 1;
        policy
    }

    /// 设置包含首次请求在内的最大总网络尝试次数（范围 `1..=16`）。
    ///
    /// # Errors
    ///
    /// 超出 `1..=16` 时返回 `HttpError::InvalidConfig { field: "max_attempts" }`。
    pub fn with_max_attempts(mut self, max_attempts: u32) -> Result<Self, HttpError> {
        if !(1..=MAX_ATTEMPTS).contains(&max_attempts) {
            return Err(HttpError::InvalidConfig {
                field: "max_attempts",
            });
        }
        self.max_attempts = max_attempts;
        Ok(self)
    }

    /// 设置首次请求之外的最大额外重试次数（范围 `0..=15`；`0` 表示禁用自动重试）。
    ///
    /// # Errors
    ///
    /// 超过 `15` 时返回 `HttpError::InvalidConfig { field: "max_retries" }`。
    pub fn with_max_retries(mut self, max_retries: u32) -> Result<Self, HttpError> {
        let Some(max_attempts) = max_retries.checked_add(1) else {
            return Err(HttpError::InvalidConfig {
                field: "max_retries",
            });
        };
        if max_attempts > MAX_ATTEMPTS {
            return Err(HttpError::InvalidConfig {
                field: "max_retries",
            });
        }
        self.max_attempts = max_attempts;
        Ok(self)
    }

    /// 设置指数退避的初始延迟与封顶最大延迟。
    ///
    /// # Errors
    ///
    /// `base_delay` 为零、`base_delay > max_delay` 或 `max_delay > 60s` 时返回
    /// `HttpError::InvalidConfig { field: "backoff" }`。
    pub fn with_backoff(
        mut self,
        base_delay: Duration,
        max_delay: Duration,
    ) -> Result<Self, HttpError> {
        if base_delay.is_zero() || base_delay > max_delay || max_delay > MAX_DELAY {
            return Err(HttpError::InvalidConfig { field: "backoff" });
        }
        self.base_delay = base_delay;
        self.max_delay = max_delay;
        Ok(self)
    }

    /// 设置指数退避的向下 Jitter 比例（范围 `0.0..=1.0`）。
    ///
    /// - `0.0`：关闭抖动，返回确定性指数退避；
    /// - `0.2`（默认）：在 `[0.8 * nominal, nominal]` 区间均匀采样；
    /// - `1.0`：Full Jitter，在 `[0, nominal]` 区间均匀采样。
    ///
    /// # Errors
    ///
    /// 传入 NaN、无穷大或超出 `0.0..=1.0` 的值返回 `HttpError::InvalidConfig { field: "jitter" }`。
    pub fn with_jitter_ratio(mut self, ratio: f64) -> Result<Self, HttpError> {
        if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
            return Err(HttpError::InvalidConfig { field: "jitter" });
        }
        self.jitter_ratio_permille = (ratio * 1000.0).round() as u16;
        Ok(self)
    }

    /// 启用或禁用单个可重试 HTTP 状态码（`100..=599`）。
    ///
    /// # Errors
    ///
    /// 状态码超出 `100..=599` 返回 `HttpError::InvalidConfig { field: "retry_status" }`。
    pub fn with_retry_status(mut self, status: u16, enabled: bool) -> Result<Self, HttpError> {
        self.statuses.set(status, enabled)?;
        Ok(self)
    }

    /// 设置是否允许对 GET/HEAD/OPTIONS 之外的非幂等方法执行自动重试。
    #[must_use]
    pub const fn with_allow_non_idempotent(mut self, allow: bool) -> Self {
        self.allow_non_idempotent = allow;
        self
    }

    /// 返回包含首次发送在内的最大总网络尝试次数（`1..=16`）。
    #[must_use]
    pub const fn max_attempts(self) -> u32 {
        self.max_attempts
    }

    /// 返回首次发送之外的最大额外重试次数（`0..=15`）。
    #[must_use]
    pub const fn max_retries(self) -> u32 {
        self.max_attempts - 1
    }

    /// 返回初始退避时长。
    #[must_use]
    pub const fn base_delay(self) -> Duration {
        self.base_delay
    }

    /// 返回最大退避封顶时长。
    #[must_use]
    pub const fn max_delay(self) -> Duration {
        self.max_delay
    }

    /// 返回当前配置的向下 Jitter 比例（`0.0..=1.0`）。
    #[must_use]
    pub fn jitter_ratio(self) -> f64 {
        f64::from(self.jitter_ratio_permille) / 1000.0
    }

    /// 返回是否允许非幂等方法自动重试。
    #[must_use]
    pub const fn allows_non_idempotent(self) -> bool {
        self.allow_non_idempotent
    }

    /// 返回底层状态码位图副本。
    #[must_use]
    pub const fn status_bitmap(self) -> StatusBitmap {
        self.statuses
    }

    /// 按升序遍历所有已启用的可重试状态码。
    pub fn retry_statuses(self) -> impl Iterator<Item = u16> {
        self.statuses.iter()
    }

    /// 判断给定方法在当前策略下是否允许自动重试。
    #[cfg(any(feature = "sync", feature = "async"))]
    pub(crate) const fn can_retry_method(self, method: &HttpMethod) -> bool {
        self.allow_non_idempotent || method.is_idempotent_safe()
    }

    /// O(1) 判断给定 HTTP 状态码是否处于重试集合中。
    #[cfg(any(feature = "sync", feature = "async"))]
    pub(crate) const fn should_retry_status(self, status: u16) -> bool {
        self.statuses.contains(status)
    }

    /// 计算第 `retry_number` 次重试（从 1 开始）的确定性标称指数退避时长。
    #[must_use]
    pub fn nominal_delay_for_retry(self, retry_number: u32) -> Duration {
        let exponent = retry_number.saturating_sub(1).min(16);
        let factor = 1u32 << exponent;
        self.base_delay
            .checked_mul(factor)
            .unwrap_or(self.max_delay)
            .min(self.max_delay)
    }

    /// 计算带随机 Jitter 的实际退避时长，确保结果始终位于 `[(1 - ratio) * nominal, nominal]` 内。
    #[must_use]
    pub fn delay_for_retry(self, retry_number: u32) -> Duration {
        let nominal = self.nominal_delay_for_retry(retry_number);
        if self.jitter_ratio_permille == 0 {
            return nominal;
        }
        let nominal_nanos = nominal.as_nanos().min(u64::MAX as u128) as u64;
        let spread =
            ((u128::from(nominal_nanos) * u128::from(self.jitter_ratio_permille)) / 1000) as u64;
        if spread == 0 {
            return nominal;
        }
        let offset = sample_uniform_inclusive(spread);
        Duration::from_nanos(nominal_nanos.saturating_sub(offset))
    }
}

/// 利用标准库 `RandomState` 与单调计数器混合生成 `[0, max_inclusive]` 均匀随机数（零外部依赖）。
fn sample_uniform_inclusive(max_inclusive: u64) -> u64 {
    let seq = JITTER_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(seq);
    let mut x = hasher.finish();
    // SplitMix64 终混提升低位均匀性。
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    let span = u128::from(max_inclusive) + 1;
    ((u128::from(x) * span) >> 64) as u64
}
