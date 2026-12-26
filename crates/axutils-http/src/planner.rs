//! 同步与异步 HTTP 客户端共享的纯状态机 [`AttemptAndCoalescePlanner`]。
//!
//! 统一收口尝试次数计数、剩余 deadline 计算、状态码/传输失败重试判定、带 Jitter 指数退避截断
//! 以及 single-flight Leader 取消后的 Follower 优雅接棒恢复决策，零 I/O 且不依赖具体运行时。

use std::time::{Duration, Instant};

use crate::{
    error::{HttpError, HttpTransportErrorKind},
    method::HttpMethod,
    prepared::transport_error,
    retry::RetryPolicy,
};

/// 单次调用在 Follower 收到 Leader 取消信号后允许重新争抢角色的最大次数，防止级联活锁。
const MAX_LEADER_RECOVERIES: u32 = 4;

/// 重试判定状态机输出动作。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RetryDecision {
    /// 无需重试，直接接受当前响应。
    Accept,
    /// 在总 deadline 允许范围内退避指定时长后发起下一次尝试。
    Sleep {
        /// 从 1 开始的重试序号。
        retry_number: u32,
        /// 已完成的尝试次数。
        attempts: u32,
        /// 含 Jitter 的本次退避时长。
        delay: Duration,
    },
    /// 剩余总预算不足以容纳本次退避，提前返回超时错误（`exhausted` 仅反映次数是否耗尽）。
    TimeoutBeforeSleep {
        /// 从 1 开始的重试序号。
        retry_number: u32,
        /// 已完成的尝试次数。
        attempts: u32,
        /// 本计划退避时长。
        delay: Duration,
        /// 应立即返回的脱敏传输超时错误。
        error: HttpError,
    },
    /// 不再重试，直接返回最终传输错误。
    Fail(HttpError),
}

/// Follower 收到 Leader 取消通知后的恢复决策。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FollowerCancelDecision {
    /// 仍有剩余时间预算且未超最大恢复次数，重新进入角色分配以选举新 Leader。
    RetryDispatch,
    /// 已耗尽自身时间预算或超过恢复次数上限，终止本次调用并返回稳定错误。
    Fail(HttpError),
}

/// 同步与异步执行器共用的纯重试与单飞恢复状态机。
#[derive(Debug)]
pub(crate) struct AttemptAndCoalescePlanner {
    /// 本次调用不可延长的绝对截止单调时间点。
    deadline: Instant,
    /// 本次调用生效的 `Copy` 重试策略。
    retry_policy: RetryPolicy,
    /// 当前请求方法在策略下是否允许自动重试。
    method_retryable: bool,
    /// 已经发起的网络尝试次数。
    attempts: u32,
    /// 已经调度的重试退避次数。
    retries: u32,
    /// Follower 在收到 Leader 取消信号后已执行的恢复接棒次数。
    leader_recoveries: u32,
}

impl AttemptAndCoalescePlanner {
    /// 基于本次请求的绝对 `deadline`、重试策略与方法初始化状态机。
    pub(crate) fn new(deadline: Instant, retry_policy: RetryPolicy, method: &HttpMethod) -> Self {
        Self {
            deadline,
            retry_policy,
            method_retryable: retry_policy.can_retry_method(method),
            attempts: 0,
            retries: 0,
            leader_recoveries: 0,
        }
    }

    /// 返回本次调用的绝对截止时间点。
    pub(crate) const fn deadline(&self) -> Instant {
        self.deadline
    }

    /// 计算当前时刻距离总 `deadline` 的剩余时间预算。
    pub(crate) fn remaining(&self, now: Instant) -> Duration {
        self.deadline.saturating_duration_since(now)
    }

    /// 开启下一次网络尝试，返回 `(本次尝试序号, 剩余时间预算)`；预算耗尽返回超时错误。
    pub(crate) fn begin_attempt(&mut self, now: Instant) -> Result<(u32, Duration), HttpError> {
        let remaining = self.remaining(now);
        if remaining.is_zero() {
            return Err(transport_error(
                HttpTransportErrorKind::Timeout,
                self.attempts,
                self.is_budget_exhausted(),
            ));
        }
        self.attempts = self.attempts.saturating_add(1);
        Ok((self.attempts, remaining))
    }

    /// 根据当前尝试收到的 HTTP 状态码决定接受响应或调度退避重试。
    pub(crate) fn on_response_status(&mut self, status: u16, now: Instant) -> RetryDecision {
        if self.can_retry_after_current() && self.retry_policy.should_retry_status(status) {
            self.schedule_backoff(now)
        } else {
            RetryDecision::Accept
        }
    }

    /// 根据当前尝试遇到的传输错误决定退避重试或立即返回最终错误。
    ///
    /// 与 [`HttpError::is_retryable`] 契约保持一致：仅 [`HttpTransportErrorKind::Connection`] 与
    /// [`HttpTransportErrorKind::Timeout`] 允许自动重试；`Tls`/`Protocol`/`Other` 属于确定性或不可重试故障，
    /// 立即返回失败，不做无效退避。
    pub(crate) fn on_transport_error(
        &mut self,
        kind: HttpTransportErrorKind,
        now: Instant,
    ) -> RetryDecision {
        if matches!(
            kind,
            HttpTransportErrorKind::Connection | HttpTransportErrorKind::Timeout
        ) && self.can_retry_after_current()
        {
            self.schedule_backoff(now)
        } else {
            RetryDecision::Fail(transport_error(
                kind,
                self.attempts,
                self.is_budget_exhausted(),
            ))
        }
    }

    /// 退避睡眠结束后重新确认总 `deadline` 是否已被系统调度延迟突破。
    pub(crate) fn check_after_sleep(&self, now: Instant) -> Result<(), HttpError> {
        if now >= self.deadline {
            return Err(transport_error(
                HttpTransportErrorKind::Timeout,
                self.attempts,
                self.is_budget_exhausted(),
            ));
        }
        Ok(())
    }

    /// Follower 收到 Leader 取消信号时，按自身剩余时间预算与最大恢复次数决定是否重新接棒。
    pub(crate) fn on_leader_cancelled(&mut self, now: Instant) -> FollowerCancelDecision {
        if self.remaining(now).is_zero() {
            return FollowerCancelDecision::Fail(HttpError::CoalescedWaitTimeout);
        }
        if self.leader_recoveries >= MAX_LEADER_RECOVERIES {
            return FollowerCancelDecision::Fail(HttpError::CoalescedRequestCancelled);
        }
        self.leader_recoveries += 1;
        FollowerCancelDecision::RetryDispatch
    }

    /// 判断当前尝试之后是否仍可继续重试。
    const fn can_retry_after_current(&self) -> bool {
        self.method_retryable && self.attempts < self.retry_policy.max_attempts()
    }

    /// 判断是否已用尽策略允许的总尝试次数。
    const fn is_budget_exhausted(&self) -> bool {
        self.attempts >= self.retry_policy.max_attempts()
    }

    /// 递增重试计数、采样带 Jitter 退避，并检查退避是否会越过总 deadline。
    fn schedule_backoff(&mut self, now: Instant) -> RetryDecision {
        self.retries = self.retries.saturating_add(1);
        let delay = self.retry_policy.delay_for_retry(self.retries);
        let remaining = self.remaining(now);
        if delay >= remaining {
            RetryDecision::TimeoutBeforeSleep {
                retry_number: self.retries,
                attempts: self.attempts,
                delay,
                error: transport_error(
                    HttpTransportErrorKind::Timeout,
                    self.attempts,
                    self.is_budget_exhausted(),
                ),
            }
        } else {
            RetryDecision::Sleep {
                retry_number: self.retries,
                attempts: self.attempts,
                delay,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{AttemptAndCoalescePlanner, FollowerCancelDecision, RetryDecision};
    use crate::{
        error::{HttpError, HttpTransportErrorKind},
        method::HttpMethod,
        retry::RetryPolicy,
    };

    #[test]
    fn planner_tracks_attempts_backoff_deadline_and_leader_recovery() {
        let now = Instant::now();
        let policy = RetryPolicy::new()
            .with_max_attempts(3)
            .unwrap()
            .with_backoff(Duration::from_millis(20), Duration::from_millis(50))
            .unwrap()
            .with_jitter_ratio(0.0)
            .unwrap();
        let mut planner = AttemptAndCoalescePlanner::new(
            now + Duration::from_millis(100),
            policy,
            &HttpMethod::Get,
        );

        assert_eq!(planner.begin_attempt(now).unwrap().0, 1);
        assert_eq!(
            planner.on_response_status(503, now),
            RetryDecision::Sleep {
                retry_number: 1,
                attempts: 1,
                delay: Duration::from_millis(20),
            }
        );
        assert!(
            planner
                .check_after_sleep(now + Duration::from_millis(20))
                .is_ok()
        );

        assert_eq!(
            planner
                .begin_attempt(now + Duration::from_millis(20))
                .unwrap()
                .0,
            2
        );
        assert_eq!(
            planner.on_transport_error(
                HttpTransportErrorKind::Connection,
                now + Duration::from_millis(20)
            ),
            RetryDecision::Sleep {
                retry_number: 2,
                attempts: 2,
                delay: Duration::from_millis(40),
            }
        );
        assert_eq!(
            planner
                .begin_attempt(now + Duration::from_millis(60))
                .unwrap()
                .0,
            3
        );
        assert_eq!(
            planner.on_response_status(503, now + Duration::from_millis(60)),
            RetryDecision::Accept
        );
        assert_eq!(
            planner.on_transport_error(
                HttpTransportErrorKind::Connection,
                now + Duration::from_millis(60)
            ),
            RetryDecision::Fail(HttpError::Transport {
                kind: HttpTransportErrorKind::Connection,
                attempts: 3,
                exhausted: true,
            })
        );

        // 确定性或不可重试传输错误（Tls/Protocol/Other）在尚有重试配额时也必须立即失败。
        for non_retryable in [
            HttpTransportErrorKind::Tls,
            HttpTransportErrorKind::Protocol,
            HttpTransportErrorKind::Other,
        ] {
            let mut fast_fail = AttemptAndCoalescePlanner::new(
                now + Duration::from_secs(5),
                policy,
                &HttpMethod::Get,
            );
            assert_eq!(fast_fail.begin_attempt(now).unwrap().0, 1);
            assert_eq!(
                fast_fail.on_transport_error(non_retryable, now),
                RetryDecision::Fail(HttpError::Transport {
                    kind: non_retryable,
                    attempts: 1,
                    exhausted: false,
                })
            );
        }

        // Leader 取消恢复上限与超时判定。
        let mut recovery =
            AttemptAndCoalescePlanner::new(now + Duration::from_secs(5), policy, &HttpMethod::Get);
        for _ in 0..4 {
            assert_eq!(
                recovery.on_leader_cancelled(now),
                FollowerCancelDecision::RetryDispatch
            );
        }
        assert_eq!(
            recovery.on_leader_cancelled(now),
            FollowerCancelDecision::Fail(HttpError::CoalescedRequestCancelled)
        );
        assert_eq!(
            recovery.on_leader_cancelled(now + Duration::from_secs(6)),
            FollowerCancelDecision::Fail(HttpError::CoalescedWaitTimeout)
        );
    }
}
