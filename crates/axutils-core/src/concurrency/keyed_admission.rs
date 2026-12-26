//! 16 分片无伪共享、拒绝零分配、支持锁中毒恢复的进程内键控准入器。

use std::{
    array,
    borrow::Borrow,
    collections::{HashSet, hash_map::RandomState},
    error::Error,
    fmt,
    hash::{BuildHasher, Hash},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
    },
};

use crate::error::{ErrorCategory, ErrorMeta};

/// 内部键集合分片数（2 的幂，便于按位掩码映射分片）。
const SHARD_COUNT: usize = 16;

/// 缓存行对齐的单个键集合分片，避免多核并发下相邻分片发生伪共享（false sharing）。
#[repr(align(64))]
struct CachePaddedShard<K: ?Sized> {
    /// 落在当前分片内的活跃键集合；每个键以单次分配的 `Arc<K>` 与凭证共享。
    keys: Mutex<HashSet<Arc<K>>>,
}

impl<K: ?Sized> CachePaddedShard<K> {
    /// 创建空分片。
    fn new() -> Self {
        Self {
            keys: Mutex::new(HashSet::new()),
        }
    }
}

/// 跨克隆实例与活跃凭证共享的内部状态。
struct AdmissionInner<K: ?Sized> {
    /// 16 个独立分片，降低不同键之间的互斥锁竞争。
    shards: [CachePaddedShard<K>; SHARD_COUNT],
    /// 实例固定随机种子哈希器，保证同一键始终路由到同一分片并抵御哈希碰撞攻击。
    hasher: RandomState,
    /// 当前活跃键总数；通过 CAS 预扣严格维护 `active_count <= capacity`。
    active_count: AtomicUsize,
    /// 最大允许同时占用的不同键数量；`0` 表示拒绝所有新准入。
    capacity: usize,
}

/// 准入失败的稳定脱敏分类，不包含调用方的键或业务数据。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub enum AdmissionError {
    /// 同一键已有活跃凭证；在容量已满时，同键冲突仍优先返回此项。
    Busy,
    /// 全局活跃占用量已达容量上限，或容量本身为零。
    Full,
}

impl fmt::Display for AdmissionError {
    /// 仅输出错误分类，不泄露准入键。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Busy => "该键已被占用",
            Self::Full => "并发准入配额已满",
        };
        formatter.write_str(message)
    }
}

impl Error for AdmissionError {}

impl ErrorMeta for AdmissionError {
    /// 同键冲突归类为状态冲突，总配额满归类为限流。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::Busy => ErrorCategory::Conflict,
            Self::Full => ErrorCategory::RateLimited,
        }
    }

    /// 返回稳定脱敏错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::Busy => "admission_busy",
            Self::Full => "admission_full",
        }
    }

    /// 准入拒绝属于瞬态争用，调用方可按退避策略重试。
    fn is_retryable(&self) -> bool {
        true
    }
}

/// 按键去重并限制总占用量的分片进程内准入器。
///
/// - 默认键类型为 `str`，可直接传入 `&str`、`String`、`Arc<str>` 等类型；亦可通过
///   [`Self::with_key_type`] 支持任意 `K: ?Sized + Eq + Hash`；
/// - 克隆实例共享同一组 16 分片集合与总配额；分别创建的实例相互独立；
/// - 拒绝路径（[`AdmissionError::Busy`] / [`AdmissionError::Full`]）在分片查找与配额检查
///   阶段均只借用键引用，不触发堆分配；准入成功时仅分配一次 `Arc<K>` 供分片与凭证共享；
/// - 若某个分片互斥锁因极端 panic 中毒，自动清除中毒标记并恢复状态，避免整实例永久不可用。
pub struct KeyedAdmission<K: ?Sized = str> {
    /// 共享内部状态。
    inner: Arc<AdmissionInner<K>>,
}

impl<K: ?Sized> Clone for KeyedAdmission<K> {
    /// 克隆准入器句柄，与原实例共享分片集合与总容量配额。
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<K: ?Sized> fmt::Debug for KeyedAdmission<K> {
    /// 调试输出仅展示容量与当前活跃计数，不加锁遍历分片，也不暴露任何业务键。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KeyedAdmission")
            .field("capacity", &self.inner.capacity)
            .field("active_count", &self.active_count())
            .finish_non_exhaustive()
    }
}

impl KeyedAdmission<str> {
    /// 创建以字符串键（`str`）标识、最大同时占用量为 `capacity` 的空准入器。
    ///
    /// `capacity == 0` 是合法配置，所有新准入均会零分配立即返回 [`AdmissionError::Full`]。
    ///
    /// # 示例
    ///
    /// ```rust
    /// use axutils_core::concurrency::{AdmissionError, KeyedAdmission};
    ///
    /// let admission = KeyedAdmission::new(1);
    /// let permit = admission.try_enter("record").unwrap();
    /// assert_eq!(admission.try_enter("record").unwrap_err(), AdmissionError::Busy);
    /// drop(permit);
    /// assert!(admission.try_enter("record").is_ok());
    /// ```
    pub fn new(capacity: usize) -> Self {
        Self::with_key_type(capacity)
    }
}

impl<K: ?Sized> KeyedAdmission<K> {
    /// 返回本准入器的最大并发总容量。
    pub fn capacity(&self) -> usize {
        self.inner.capacity
    }

    /// 返回当前处于活跃占用状态的键总数快照。
    pub fn active_count(&self) -> usize {
        self.inner.active_count.load(Ordering::Acquire)
    }
}

impl<K: ?Sized + Eq + Hash> KeyedAdmission<K> {
    /// 创建指定键类型 `K`、最大同时占用量为 `capacity` 的空准入器。
    pub fn with_key_type(capacity: usize) -> Self {
        Self {
            inner: Arc::new(AdmissionInner {
                shards: array::from_fn(|_| CachePaddedShard::new()),
                hasher: RandomState::new(),
                active_count: AtomicUsize::new(0),
                capacity,
            }),
        }
    }

    /// 尝试独占 `key` 并取得一个总配额名额。
    ///
    /// - 容量为零时直接返回 [`AdmissionError::Full`]（不加锁、不分配）；
    /// - 否则仅锁定该键所属的单个分片：先检查同键重复（优先返回 [`AdmissionError::Busy`]），
    ///   再通过 `AtomicUsize` CAS 预扣总配额（满额返回 [`AdmissionError::Full`]）；
    /// - 拒绝路径绝不调用 `key.into()`，从而对借用键（如 `&str`）保持严格零堆分配；
    /// - 准入成功时仅构造一次 `Arc<K>` 供分片集合与 [`KeyedPermit`] 共享。
    pub fn try_enter<Q>(&self, key: Q) -> Result<KeyedPermit<K>, AdmissionError>
    where
        Q: Borrow<K> + Into<Arc<K>>,
    {
        if self.inner.capacity == 0 {
            return Err(AdmissionError::Full);
        }

        let key_ref = key.borrow();
        let shard_idx = self.shard_index(key_ref);
        let mut shard = lock_shard_recover(&self.inner.shards[shard_idx].keys);

        // 同键重复优先于总配额判断，保证容量恰好满额时仍准确报告同键冲突。
        if shard.contains(key_ref) {
            return Err(AdmissionError::Busy);
        }

        // 在持有分片锁的前提下 CAS 预扣全局配额，避免先分配键对象或总占用超限。
        let mut reservation = self.try_reserve_slot()?;

        // 仅在真正通过全部校验后才构造一次 Arc<K> 并在集合与凭证间共享。
        let shared_key: Arc<K> = key.into();
        let inserted = shard.insert(Arc::clone(&shared_key));
        debug_assert!(inserted, "分片锁内已确认不存在重复键");
        reservation.commit();
        drop(shard);

        Ok(KeyedPermit {
            inner: Arc::clone(&self.inner),
            shard_idx,
            key: shared_key,
        })
    }

    /// 以只读借用尝试独占自定义 `Clone` 键；拒绝路径严格零分配，仅成功时克隆一次入 `Arc<K>`。
    pub fn try_enter_ref(&self, key: &K) -> Result<KeyedPermit<K>, AdmissionError>
    where
        K: Clone,
    {
        if self.inner.capacity == 0 {
            return Err(AdmissionError::Full);
        }

        let shard_idx = self.shard_index(key);
        let mut shard = lock_shard_recover(&self.inner.shards[shard_idx].keys);

        if shard.contains(key) {
            return Err(AdmissionError::Busy);
        }

        let mut reservation = self.try_reserve_slot()?;
        let shared_key = Arc::new(key.clone());
        let inserted = shard.insert(Arc::clone(&shared_key));
        debug_assert!(inserted, "分片锁内已确认不存在重复键");
        reservation.commit();
        drop(shard);

        Ok(KeyedPermit {
            inner: Arc::clone(&self.inner),
            shard_idx,
            key: shared_key,
        })
    }

    /// 使用实例固定哈希器计算键对应的分片下标。
    fn shard_index(&self, key: &K) -> usize {
        (self.inner.hasher.hash_one(key) as usize) & (SHARD_COUNT - 1)
    }

    /// 通过 `compare_exchange_weak` 预扣 1 个全局配额并返回自动回滚守卫。
    fn try_reserve_slot(&self) -> Result<SlotReservation<'_>, AdmissionError> {
        let mut current = self.inner.active_count.load(Ordering::Acquire);
        loop {
            if current >= self.inner.capacity {
                return Err(AdmissionError::Full);
            }
            match self.inner.active_count.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(SlotReservation {
                        counter: &self.inner.active_count,
                        committed: false,
                    });
                }
                Err(observed) => current = observed,
            }
        }
    }
}

/// 保护预扣配额的 RAII 守卫；若插入键集合前发生 panic，自动归还已预扣名额。
struct SlotReservation<'a> {
    /// 指向共享活跃计数器的引用。
    counter: &'a AtomicUsize,
    /// 是否已成功完成键登记。
    committed: bool,
}

impl SlotReservation<'_> {
    /// 标记预扣名额已正式提交给凭证所有权，不再在析构时回滚。
    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for SlotReservation<'_> {
    /// 未提交时归还预扣的 1 个名额，防止自定义键操作 panic 导致配额永久泄漏。
    fn drop(&mut self) {
        if !self.committed {
            self.counter.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// 持有一个键与一个总配额名额的独占凭证，丢弃时自动归还占用。
///
/// 凭证不可克隆且不持有互斥锁，可安全跨线程或跨越 `.await` 点移动。
/// 即使底层分片互斥锁曾发生中毒，`Drop` 也会恢复锁状态并准确归还键与全局配额。
#[must_use = "操作结束前必须持有准入凭证"]
pub struct KeyedPermit<K: ?Sized + Eq + Hash = str> {
    /// 所属准入器的共享内部状态，确保原准入器句柄先释放后仍可完成清理。
    inner: Arc<AdmissionInner<K>>,
    /// 本键所属分片下标，释放时无需重新哈希。
    shard_idx: usize,
    /// 本凭证独占的共享键引用；绝不通过调试输出泄露。
    key: Arc<K>,
}

impl<K: ?Sized + Eq + Hash> fmt::Debug for KeyedPermit<K> {
    /// 调试输出隐藏键及内部分片状态。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KeyedPermit")
            .finish_non_exhaustive()
    }
}

impl<K: ?Sized + Eq + Hash> Drop for KeyedPermit<K> {
    /// 先从分片移除键再递减全局活跃计数，保证总活跃数绝不会在观察者视角下超额。
    fn drop(&mut self) {
        let removed = {
            let mut shard = lock_shard_recover(&self.inner.shards[self.shard_idx].keys);
            shard.remove(&self.key)
        };
        if removed {
            self.inner.active_count.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// 获取分片互斥锁并在中毒时清除中毒标记、安全恢复内部状态。
fn lock_shard_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            mutex.clear_poison();
            poisoned.into_inner()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::panic::catch_unwind;

    use super::{AdmissionError, KeyedAdmission};

    #[test]
    fn poison_recovers_cleanly_for_both_permit_cleanup_and_future_admissions() {
        let admission = KeyedAdmission::new(2);
        let permit = admission.try_enter("held").unwrap();
        let shard_idx = admission.shard_index("held");

        assert!(
            catch_unwind(|| {
                let _locked = admission.inner.shards[shard_idx].keys.lock().unwrap();
                panic!("simulate shard poison");
            })
            .is_err()
        );

        // 中毒恢复后，同键仍返回 Busy，不同键仍可正常准入。
        assert_eq!(
            admission.try_enter("held").unwrap_err(),
            AdmissionError::Busy
        );
        let other = admission.try_enter("other").unwrap();
        assert_eq!(admission.active_count(), 2);

        drop(permit);
        assert_eq!(admission.active_count(), 1);
        assert!(admission.try_enter("held").is_ok());
        drop(other);
        assert_eq!(admission.active_count(), 0);
    }
}
