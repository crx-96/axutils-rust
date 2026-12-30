//! 外部 Tokio `runtime::Id` 计时器能力探测、有界 FIFO 缓存与作用域登记守卫。

use std::collections::{HashSet, VecDeque};
#[cfg(panic = "unwind")]
use std::{panic::catch_unwind, time::Duration};

use tokio::runtime::Id;
#[cfg(panic = "unwind")]
use tokio::time;

use super::Shared;

/// 缓存探测成功的外部 Tokio `runtime::Id` 数量上限，防止短期 runtime 持续创建导致内存增长。
const MAX_CACHED_PROBED_RUNTIMES: usize = 16;

/// 维护已显式登记及已探测确认启用 time driver 的 runtime 标识集合。
pub(super) struct RuntimeTimeCache {
    /// 仍由 `with_time_runtime` 借用作用域持有的 runtime 集合。
    timed_runtimes: HashSet<Id>,
    /// 已通过 `probe_time_driver` 确认启用了 time driver 的外部 runtime 有界 FIFO 缓存。
    probed_runtimes: VecDeque<Id>,
}

impl RuntimeTimeCache {
    /// 初始化空的 runtime 计时能力缓存。
    pub(super) fn new() -> Self {
        Self {
            timed_runtimes: HashSet::new(),
            probed_runtimes: VecDeque::new(),
        }
    }

    /// 判断给定 `runtime_id` 是否已命中显式登记或探测缓存。
    pub(super) fn is_known(&self, runtime_id: &Id) -> bool {
        self.timed_runtimes.contains(runtime_id) || self.probed_runtimes.contains(runtime_id)
    }

    /// 登记由 `with_time_runtime` 显式启用 time driver 的 runtime，返回是否首次插入。
    pub(super) fn insert_timed(&mut self, runtime_id: Id) -> bool {
        self.timed_runtimes.insert(runtime_id)
    }

    /// 撤销显式作用域登记。
    pub(super) fn remove_timed(&mut self, runtime_id: &Id) {
        self.timed_runtimes.remove(runtime_id);
    }

    /// 写入已探测成功的外部 runtime 标识，超上限时按 FIFO 逐出最早项。
    pub(super) fn cache_probed(&mut self, runtime_id: Id) {
        if !self.probed_runtimes.contains(&runtime_id) {
            if self.probed_runtimes.len() >= MAX_CACHED_PROBED_RUNTIMES {
                self.probed_runtimes.pop_front();
            }
            self.probed_runtimes.push_back(runtime_id);
        }
    }
}

/// 探测当前外部 Tokio runtime 是否启用了 time driver。
pub(super) fn probe_time_driver() -> bool {
    #[cfg(panic = "unwind")]
    {
        catch_unwind(|| time::sleep(Duration::ZERO)).is_ok()
    }
    #[cfg(not(panic = "unwind"))]
    {
        false
    }
}

/// 显式 `with_time_runtime` 作用域守卫，保证离开作用域时先移除 `Id` 登记再释放 runtime。
pub(super) struct TimeRegistration<'a> {
    /// 目标共享状态。
    shared: &'a Shared,
    /// 当前作用域借用的 runtime 标识。
    id: Id,
    /// 是否由本次进入新增（防嵌套重入提前删除）。
    inserted: bool,
}

impl<'a> TimeRegistration<'a> {
    /// 创建绑定到指定共享状态的显式 runtime 作用域守卫。
    pub(super) fn new(shared: &'a Shared, id: Id, inserted: bool) -> Self {
        Self {
            shared,
            id,
            inserted,
        }
    }
}

impl Drop for TimeRegistration<'_> {
    /// 退出作用域时撤销本次登记。
    fn drop(&mut self) {
        if self.inserted {
            self.shared.lock().runtime_times.remove_timed(&self.id);
        }
    }
}
