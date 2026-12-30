//! 同步与异步 single-flight 单次完成槽（`SyncFlight` / `AsyncFlight`）及 Leader RAII 守卫。

#[cfg(feature = "async")]
use std::pin::pin;
#[cfg(feature = "sync")]
use std::sync::Condvar;
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

#[cfg(feature = "async")]
use tokio::{sync::Notify, time as tokio_time};

use super::{FlightOutcome, RequestKey, ShardedCoalesceState, recover_lock};
use crate::{error::HttpError, prepared::PreparedRequest, response::HttpResponse};

/// 同步 single-flight 单次完成槽，支持多 Follower 按各自 deadline 等待与取消恢复。
#[cfg(feature = "sync")]
pub(crate) struct SyncFlight {
    /// 首次发布的完成或取消结果。
    outcome: Mutex<Option<FlightOutcome>>,
    /// 用于唤醒所有等待本槽位的同步线程。
    condition: Condvar,
}

#[cfg(feature = "sync")]
impl SyncFlight {
    /// 创建未完成的同步完成槽。
    pub(crate) fn new() -> Self {
        Self {
            outcome: Mutex::new(None),
            condition: Condvar::new(),
        }
    }

    /// 首次发布结果并唤醒全部等待线程；重复发布自动忽略。
    pub(crate) fn publish(&self, outcome: FlightOutcome) {
        let mut guard = recover_lock(&self.outcome);
        if guard.is_none() {
            *guard = Some(outcome);
            self.condition.notify_all();
        }
    }

    /// 按调用方自身 `deadline` 阻塞等待结果；超时返回 `Err(HttpError::CoalescedWaitTimeout)`。
    pub(crate) fn wait(&self, deadline: Instant) -> Result<FlightOutcome, HttpError> {
        let mut guard = recover_lock(&self.outcome);
        loop {
            if let Some(outcome) = guard.as_ref() {
                return Ok(outcome.clone());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(HttpError::CoalescedWaitTimeout);
            }
            let (next_guard, wait_result) = self
                .condition
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard = next_guard;
            if wait_result.timed_out() && guard.is_none() {
                return Err(HttpError::CoalescedWaitTimeout);
            }
        }
    }
}

/// 同步 Leader RAII 守卫：在正常完成前发生 panic 时自动撤销占位并广播 `Cancelled`。
#[cfg(feature = "sync")]
pub(crate) struct SyncLeaderGuard<'a> {
    /// 所属 16 分片合并状态。
    state: &'a ShardedCoalesceState<SyncFlight>,
    /// 本次 Leader 占用的键。
    key: Arc<RequestKey>,
    /// 关联的完成槽。
    flight: Arc<SyncFlight>,
    /// 已准备好的请求上下文。
    pub(crate) prepared: PreparedRequest,
    /// 标记是否已显式发布完成。
    finished: bool,
}

#[cfg(feature = "sync")]
impl<'a> SyncLeaderGuard<'a> {
    /// 接管已登记的同步 Leader 占位。
    pub(crate) fn new(
        state: &'a ShardedCoalesceState<SyncFlight>,
        key: Arc<RequestKey>,
        flight: Arc<SyncFlight>,
        prepared: PreparedRequest,
    ) -> Self {
        Self {
            state,
            key,
            flight,
            prepared,
            finished: false,
        }
    }

    /// 正常发布完成结果（按需写缓存 -> 释放占位 -> 唤醒 Follower）。
    pub(crate) fn finish(
        mut self,
        result: Result<HttpResponse, HttpError>,
    ) -> Result<HttpResponse, HttpError> {
        self.finished = true;
        self.state
            .finish_leader(&self.key, &self.flight, &self.prepared, Some(&result));
        self.flight
            .publish(FlightOutcome::Completed(result.clone()));
        result
    }
}

#[cfg(feature = "sync")]
impl Drop for SyncLeaderGuard<'_> {
    /// 异常 unwind 时自动释放占位并广播 `Cancelled`，触发 Follower 优雅接棒。
    fn drop(&mut self) {
        if !self.finished {
            self.state
                .finish_leader(&self.key, &self.flight, &self.prepared, None);
            self.flight.publish(FlightOutcome::Cancelled);
        }
    }
}

/// 异步 single-flight 单次完成槽，栈上固定 `Notified` 避免每轮等待堆分配。
#[cfg(feature = "async")]
pub(crate) struct AsyncFlight {
    /// 首次发布的完成或取消结果。
    outcome: Mutex<Option<FlightOutcome>>,
    /// 通知所有异步等待者重新检查 `outcome`。
    notify: Notify,
}

#[cfg(feature = "async")]
impl AsyncFlight {
    /// 创建未完成的异步完成槽。
    pub(crate) fn new() -> Self {
        Self {
            outcome: Mutex::new(None),
            notify: Notify::new(),
        }
    }

    /// 首次发布结果并唤醒全部已登记异步等待者。
    pub(crate) fn publish(&self, outcome: FlightOutcome) {
        let mut guard = recover_lock(&self.outcome);
        if guard.is_none() {
            *guard = Some(outcome);
            self.notify.notify_waiters();
        }
    }

    /// 按调用方自身 `deadline` 异步等待结果；超时返回 `Err(HttpError::CoalescedWaitTimeout)`。
    pub(crate) async fn wait(&self, deadline: Instant) -> Result<FlightOutcome, HttpError> {
        loop {
            if let Some(outcome) = recover_lock(&self.outcome).as_ref() {
                return Ok(outcome.clone());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(HttpError::CoalescedWaitTimeout);
            }
            let mut notified = pin!(self.notify.notified());
            notified.as_mut().enable();
            if let Some(outcome) = recover_lock(&self.outcome).as_ref() {
                return Ok(outcome.clone());
            }
            if tokio_time::timeout(remaining, notified).await.is_err() {
                return Err(HttpError::CoalescedWaitTimeout);
            }
        }
    }
}

/// 异步 Leader RAII 守卫：当 Leader Future 被取消或 drop 时撤销占位并广播 `Cancelled`，
/// 促使剩余 Follower 自动重新选举新 Leader 优雅完成请求。
#[cfg(feature = "async")]
pub(crate) struct AsyncLeaderGuard<'a> {
    /// 所属 16 分片合并状态。
    state: &'a ShardedCoalesceState<AsyncFlight>,
    /// 本次 Leader 占用的键。
    key: Arc<RequestKey>,
    /// 关联的异步完成槽。
    flight: Arc<AsyncFlight>,
    /// 已准备好的请求上下文。
    pub(crate) prepared: PreparedRequest,
    /// 标记是否已显式发布完成。
    finished: bool,
}

#[cfg(feature = "async")]
impl<'a> AsyncLeaderGuard<'a> {
    /// 接管已登记的异步 Leader 占位。
    pub(crate) fn new(
        state: &'a ShardedCoalesceState<AsyncFlight>,
        key: Arc<RequestKey>,
        flight: Arc<AsyncFlight>,
        prepared: PreparedRequest,
    ) -> Self {
        Self {
            state,
            key,
            flight,
            prepared,
            finished: false,
        }
    }

    /// 正常发布完成结果（按需写缓存 -> 释放占位 -> 唤醒 Follower）。
    pub(crate) fn finish(
        mut self,
        result: Result<HttpResponse, HttpError>,
    ) -> Result<HttpResponse, HttpError> {
        self.finished = true;
        self.state
            .finish_leader(&self.key, &self.flight, &self.prepared, Some(&result));
        self.flight
            .publish(FlightOutcome::Completed(result.clone()));
        result
    }
}

#[cfg(feature = "async")]
impl Drop for AsyncLeaderGuard<'_> {
    /// Future 被外部取消或 panic 时，同步清理占位并广播 `Cancelled` 唤醒 Follower 接棒。
    fn drop(&mut self) {
        if !self.finished {
            self.state
                .finish_leader(&self.key, &self.flight, &self.prepared, None);
            self.flight.publish(FlightOutcome::Cancelled);
        }
    }
}
