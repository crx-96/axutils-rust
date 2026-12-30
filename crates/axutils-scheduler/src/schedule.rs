//! 已校验调度策略的时间锚点与串行执行循环。

use std::{
    future::Future,
    time::{Duration, SystemTime},
};

use tokio::time::{self, Instant, MissedTickBehavior};

use crate::{config::TaskSchedule, cron::CronSchedule, error::SchedulerError};

/// 注册前已完成校验的调度参数，首次触发统一锚定 monotonic deadline。
pub(crate) enum ValidatedSchedule {
    /// 仅执行一次的目标 monotonic 时刻。
    Once(Instant),
    /// 固定周期，首次时刻锚定注册时刻，跳过错过的 tick 防止追赶风暴。
    Interval {
        /// 注册时刻计算出的首次触发点。
        start: Instant,
        /// 已校验非零的间隔周期。
        period: Duration,
    },
    /// 已编译 cron 规则与注册时计算的首次 deadline；后续按墙钟重新计算。
    Cron(Box<CronSchedule>, Instant),
}

/// 在发布后台任务前校验调度参数并确定首次触发时间锚点。
pub(crate) fn validate(schedule: TaskSchedule) -> Result<ValidatedSchedule, SchedulerError> {
    match schedule {
        TaskSchedule::Once(delay) => Instant::now()
            .checked_add(delay)
            .map(ValidatedSchedule::Once)
            .ok_or(SchedulerError::InvalidSchedule),
        TaskSchedule::Interval(period) if period.is_zero() => Err(SchedulerError::InvalidSchedule),
        TaskSchedule::Interval(period) => Instant::now()
            .checked_add(period)
            .map(|start| ValidatedSchedule::Interval { start, period })
            .ok_or(SchedulerError::InvalidSchedule),
        TaskSchedule::Cron {
            expression,
            timezone,
        } => {
            let compiled = CronSchedule::parse(&expression, &timezone)?;
            let deadline = cron_deadline(&compiled)?;
            Ok(ValidatedSchedule::Cron(Box::new(compiled), deadline))
        }
    }
}

/// 校验带首次延迟的固定周期调度（允许 `initial_delay == Duration::ZERO` 立即首次触发）。
pub(crate) fn validate_interval_with_initial_delay(
    initial_delay: Duration,
    period: Duration,
) -> Result<ValidatedSchedule, SchedulerError> {
    if period.is_zero() {
        return Err(SchedulerError::InvalidSchedule);
    }
    let start = Instant::now()
        .checked_add(initial_delay)
        .ok_or(SchedulerError::InvalidSchedule)?;
    // 同时校验首次触发点加上首个周期不溢出，防止后台 tick 推进时 panic。
    start
        .checked_add(period)
        .ok_or(SchedulerError::InvalidSchedule)?;
    Ok(ValidatedSchedule::Interval { start, period })
}

/// 纯本地校验调度规则合法性（不消耗所有权、不依赖 Tokio runtime）。
pub(crate) fn validate_ref(schedule: &TaskSchedule) -> Result<(), SchedulerError> {
    next_delay_from(schedule, SystemTime::now()).map(|_| ())
}

/// 纯本地计算给定基准墙钟 `now` 下的下一次触发延迟。
pub(crate) fn next_delay_from(
    schedule: &TaskSchedule,
    now: SystemTime,
) -> Result<Duration, SchedulerError> {
    match schedule {
        TaskSchedule::Once(delay) => {
            Instant::now()
                .checked_add(*delay)
                .ok_or(SchedulerError::InvalidSchedule)?;
            Ok(*delay)
        }
        TaskSchedule::Interval(period) if period.is_zero() => Err(SchedulerError::InvalidSchedule),
        TaskSchedule::Interval(period) => {
            Instant::now()
                .checked_add(*period)
                .ok_or(SchedulerError::InvalidSchedule)?;
            Ok(*period)
        }
        TaskSchedule::Cron {
            expression,
            timezone,
        } => {
            let compiled = CronSchedule::parse(expression, timezone)?;
            compiled.delay_from(now)
        }
    }
}

/// 采样当前墙钟与 monotonic 起点，避免计算耗时延长或提前触发。
fn cron_deadline(schedule: &CronSchedule) -> Result<Instant, SchedulerError> {
    let wall_now = SystemTime::now();
    let start = Instant::now();
    let delay = schedule.delay_from(wall_now)?;
    start.checked_add(delay).ok_or(SchedulerError::InvalidCron)
}

/// 按既定调度规则串行驱动业务异步回调。
pub(crate) async fn run<F, Fut>(schedule: ValidatedSchedule, callback: F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = ()>,
{
    match schedule {
        ValidatedSchedule::Once(deadline) => {
            time::sleep_until(deadline).await;
            callback().await;
        }
        ValidatedSchedule::Interval { start, period } => {
            let mut interval = time::interval_at(start, period);
            interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                callback().await;
            }
        }
        ValidatedSchedule::Cron(schedule, mut deadline) => loop {
            time::sleep_until(deadline).await;
            callback().await;
            let Ok(next_deadline) = cron_deadline(&schedule) else {
                break;
            };
            deadline = next_deadline;
        },
    }
}
