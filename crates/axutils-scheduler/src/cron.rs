//! 基于 `jiff::tz::TimeZone` 与 `croner`（关闭 `chrono`）的 6 段 cron 解析与下次触发计算。
//!
//! 严格保留与旧版一致的 IANA DST 跳变（gap）前移及回拨折叠（fold）去重语义：
//! 对重复墙钟时间只触发首次出现，第二次出现的间隔点通过指数探测 + 二分法跳过。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use croner::{
    Cron,
    parser::{CronParser, Seconds, Year},
};
use jiff::{
    SignedDuration, Timestamp, ZonedDateTime,
    civil::DateTime as CivilDateTime,
    tz::{AmbiguousOffset, TimeZone},
};

use crate::error::SchedulerError;

/// Cron 表达式最大允许字节数。
const MAX_CRON_BYTES: usize = 256;

/// IANA 时区名称最大允许字节数。
const MAX_TIMEZONE_BYTES: usize = 128;

/// 搜索 DST 重复区间结束边界时的最大探测跨度（48 小时，防止异常 tzdb 死循环）。
const MAX_OVERLAP_SECONDS: i64 = 172_800;

/// 支持的月份英文缩写（大小写不敏感）。
const MONTH_NAMES: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];

/// 支持的星期英文缩写（大小写不敏感）。
const WEEKDAY_NAMES: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];

/// 已校验并绑定 IANA 时区的 6 段 cron 调度规则。
pub(crate) struct CronSchedule {
    /// 编译后的 `croner` 匹配模式。
    cron: Cron,
    /// `jiff` IANA 时区（内嵌 `tzdb-bundle-always` 支持离线完整时区库）。
    timezone: TimeZone,
}

impl CronSchedule {
    /// 校验表达式长度/字段语法与 IANA 时区，构造 [`CronSchedule`]。
    pub(crate) fn parse(expression: &str, timezone: &str) -> Result<Self, SchedulerError> {
        if expression.len() > MAX_CRON_BYTES || !has_supported_fields(expression) {
            return Err(SchedulerError::InvalidCron);
        }
        if timezone.len() > MAX_TIMEZONE_BYTES {
            return Err(SchedulerError::InvalidTimezone);
        }
        let timezone = TimeZone::get(timezone).map_err(|_| SchedulerError::InvalidTimezone)?;
        let cron = CronParser::builder()
            .seconds(Seconds::Required)
            .year(Year::Disallowed)
            .alternative_weekdays(false)
            .dom_and_dow(false)
            .sloppy_ranges(true)
            .build()
            .parse(expression)
            .map_err(|_| SchedulerError::InvalidCron)?;
        Ok(Self { cron, timezone })
    }

    /// 从采样的墙钟时刻计算到下一次有效触发的正延迟，保留采样的亚秒精度。
    pub(crate) fn delay_from(&self, now: SystemTime) -> Result<Duration, SchedulerError> {
        let elapsed = now
            .duration_since(UNIX_EPOCH)
            .map_err(|_| SchedulerError::InvalidCron)?;
        let seconds = i64::try_from(elapsed.as_secs()).map_err(|_| SchedulerError::InvalidCron)?;
        let nanos =
            i32::try_from(elapsed.subsec_nanos()).map_err(|_| SchedulerError::InvalidCron)?;

        let now_ts = Timestamp::new(seconds, nanos).map_err(|_| SchedulerError::InvalidCron)?;
        // 截断至整秒作为 croner 查找起点，保证结果严格晚于原始亚秒采样时刻。
        let search_ts = Timestamp::new(seconds, 0).map_err(|_| SchedulerError::InvalidCron)?;
        let search_local = search_ts.to_zoned_datetime(self.timezone.clone());

        let mut next_local = self
            .cron
            .find_next_occurrence(&search_local, false)
            .map_err(|_| SchedulerError::InvalidCron)?;

        // 若命中 DST 回拨折叠的第二次出现，跳至重复区间结束后的首个匹配时刻。
        let next_civil = next_local.datetime();
        let ambiguous = self.timezone.to_ambiguous_zoned_datetime(next_civil);
        if matches!(ambiguous.offset(), AmbiguousOffset::Fold { .. }) {
            let later = ambiguous.later().map_err(|_| SchedulerError::InvalidCron)?;
            if next_local.timestamp() == later.timestamp() {
                next_local = self.next_after_repeated_range(next_civil)?;
            }
        }

        if next_local.subsec_nanosecond() != 0 {
            return Err(SchedulerError::InvalidCron);
        }
        let delta = now_ts.duration_until(next_local.timestamp());
        if delta <= SignedDuration::ZERO {
            return Err(SchedulerError::InvalidCron);
        }
        Duration::try_from(delta).map_err(|_| SchedulerError::InvalidCron)
    }

    /// 从已知的 DST 重复墙钟时刻起，用指数探测 + 二分法定位重复区间结束后的首个匹配时刻。
    fn next_after_repeated_range(
        &self,
        repeated_civil: CivilDateTime,
    ) -> Result<ZonedDateTime, SchedulerError> {
        let mut upper = 1_i64;
        loop {
            let probe = repeated_civil
                .checked_add(SignedDuration::from_secs(upper))
                .map_err(|_| SchedulerError::InvalidCron)?;
            if !self.is_fold(probe) {
                break;
            }
            if upper == MAX_OVERLAP_SECONDS {
                return Err(SchedulerError::InvalidCron);
            }
            upper = (upper * 2).min(MAX_OVERLAP_SECONDS);
        }

        let mut lower = 0_i64;
        while lower + 1 < upper {
            let middle = lower + (upper - lower) / 2;
            let probe = repeated_civil
                .checked_add(SignedDuration::from_secs(middle))
                .map_err(|_| SchedulerError::InvalidCron)?;
            if self.is_fold(probe) {
                lower = middle;
            } else {
                upper = middle;
            }
        }

        let boundary_civil = repeated_civil
            .checked_add(SignedDuration::from_secs(upper))
            .map_err(|_| SchedulerError::InvalidCron)?;
        let boundary = self
            .timezone
            .to_ambiguous_zoned_datetime(boundary_civil)
            .unambiguous()
            .map_err(|_| SchedulerError::InvalidCron)?;
        if self
            .cron
            .is_time_matching(&boundary)
            .map_err(|_| SchedulerError::InvalidCron)?
        {
            return Ok(boundary);
        }
        self.cron
            .find_next_occurrence(&boundary, false)
            .map_err(|_| SchedulerError::InvalidCron)
    }

    /// 判断给定的本地墙钟时间是否处于 DST 回拨折叠区间内。
    fn is_fold(&self, civil: CivilDateTime) -> bool {
        matches!(
            self.timezone.to_ambiguous_zoned_datetime(civil).offset(),
            AmbiguousOffset::Fold { .. }
        )
    }
}

/// 在 `croner` 解析前流式校验 6 段字段结构、禁用扩展符号及完整月份/星期名称。
fn has_supported_fields(expression: &str) -> bool {
    let mut count = 0usize;
    for field in expression.split_whitespace() {
        if count >= 6 {
            return false;
        }
        // 保留单值步进 `5/10`，拒绝省略起点的 `/10` 及非 POSIX 扩展符号。
        if field.split(',').any(|item| item.starts_with('/'))
            || field
                .chars()
                .any(|value| matches!(value, '#' | '+' | '?' | '@'))
        {
            return false;
        }
        let names: &[&str] = match count {
            4 => &MONTH_NAMES,
            5 => &WEEKDAY_NAMES,
            _ => &[],
        };
        let valid_tokens = field.split([',', '-', '/']).all(|token| {
            !token.bytes().any(|byte| byte.is_ascii_alphabetic())
                || names.iter().any(|name| token.eq_ignore_ascii_case(name))
        });
        if !valid_tokens {
            return false;
        }
        count += 1;
    }
    count == 6
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use jiff::Timestamp;

    use super::{CronSchedule, SchedulerError};

    fn utc_time(text: &str) -> SystemTime {
        let ts: Timestamp = text.parse().unwrap();
        UNIX_EPOCH
            + Duration::new(
                u64::try_from(ts.as_second()).unwrap(),
                u32::try_from(ts.subsec_nanosecond()).unwrap(),
            )
    }

    #[test]
    fn dst_gap_and_overlap_behave_consistently_with_jiff() {
        let gap = CronSchedule::parse("0 30 2 * * *", "America/New_York").unwrap();
        assert_eq!(
            gap.delay_from(utc_time("2025-03-09T06:59:59Z")).unwrap(),
            Duration::from_secs(1)
        );

        let overlap = CronSchedule::parse("0 30 1 * * *", "America/New_York").unwrap();
        assert_eq!(
            overlap
                .delay_from(utc_time("2025-11-02T04:59:59Z"))
                .unwrap(),
            Duration::from_secs(30 * 60 + 1)
        );
        assert!(
            overlap
                .delay_from(utc_time("2025-11-02T05:30:00Z"))
                .unwrap()
                > Duration::from_secs(23 * 60 * 60)
        );
        assert_eq!(
            overlap
                .delay_from(utc_time("2025-11-02T06:10:00Z"))
                .unwrap(),
            Duration::from_secs(24 * 60 * 60 + 20 * 60)
        );

        let overlap_interval = CronSchedule::parse("0 */10 * * * *", "America/New_York").unwrap();
        for (instant, expected_minutes) in [
            ("2025-11-02T05:10:00Z", 10),
            ("2025-11-02T05:50:00Z", 70),
            ("2025-11-02T06:10:00Z", 50),
        ] {
            assert_eq!(
                overlap_interval.delay_from(utc_time(instant)).unwrap(),
                Duration::from_secs(expected_minutes * 60),
                "unexpected delay at {instant}"
            );
        }
    }

    #[test]
    fn dst_overlap_skips_half_hour_fold_in_lord_howe() {
        let schedule = CronSchedule::parse("0 5-59/10 * * * *", "Australia/Lord_Howe").unwrap();
        assert_eq!(
            schedule
                .delay_from(utc_time("2025-04-05T14:55:00Z"))
                .unwrap(),
            Duration::from_secs(40 * 60)
        );
        assert_eq!(
            schedule
                .delay_from(utc_time("2025-04-05T15:15:00Z"))
                .unwrap(),
            Duration::from_secs(20 * 60)
        );
    }

    #[test]
    fn posix_semantics_named_ranges_and_rejections() {
        let step = CronSchedule::parse("0 5/10 * * * *", "UTC").unwrap();
        assert_eq!(
            step.delay_from(utc_time("2025-01-01T00:05:00Z")).unwrap(),
            Duration::from_secs(10 * 60)
        );
        assert!(CronSchedule::parse("0 /10 * * * *", "UTC").is_err());
        assert!(CronSchedule::parse("0 5,/10 * * * *", "UTC").is_err());

        let sun = CronSchedule::parse("0 0 0 * * SUN-SUN", "UTC").unwrap();
        assert_eq!(
            sun.delay_from(utc_time("2025-01-06T00:00:00Z")).unwrap(),
            Duration::from_secs(6 * 24 * 60 * 60)
        );

        let or_sem = CronSchedule::parse("0 0 0 15 * FRI", "UTC").unwrap();
        assert_eq!(
            or_sem.delay_from(utc_time("2025-01-01T00:00:00Z")).unwrap(),
            Duration::from_secs(2 * 24 * 60 * 60)
        );

        for (expression, start, next) in [
            (
                "0 0 0 * jAn-MaY/2,SEP *",
                "2025-01-31T00:00:00Z",
                "2025-03-01T00:00:00Z",
            ),
            (
                "0 0 0 * jAn-MaY/2,SEP *",
                "2025-05-31T00:00:00Z",
                "2025-09-01T00:00:00Z",
            ),
            (
                "0 0 0 * * mOn-fRi/2,SUN",
                "2025-01-06T00:00:00Z",
                "2025-01-08T00:00:00Z",
            ),
            (
                "0 0 0 * * mOn-fRi/2,SUN",
                "2025-01-10T00:00:00Z",
                "2025-01-12T00:00:00Z",
            ),
        ] {
            let schedule = CronSchedule::parse(expression, "UTC").unwrap();
            let start_time = utc_time(start);
            assert_eq!(
                start_time + schedule.delay_from(start_time).unwrap(),
                utc_time(next)
            );
        }

        for invalid in [
            "0 0 0 * JANFEB *",
            "0 0 0 * jan2 *",
            "0 0 0 * 0JAN *",
            "0 0 0 * * SUNMON",
            "0 0 0 * * sun1,FRI",
            "0 0 0 * MON *",
            "0 0 0 * * JAN",
            "0 0 0 15W * *",
            "0 0 0 L * *",
            "0 0 0 * * FRI#1",
            "0 0 0 1+2 * *",
            "0 0 0 ? * *",
        ] {
            assert!(
                matches!(
                    CronSchedule::parse(invalid, "UTC"),
                    Err(SchedulerError::InvalidCron)
                ),
                "{invalid}"
            );
        }

        let shanghai = CronSchedule::parse("0 0 0 * * *", "Asia/Shanghai").unwrap();
        assert_eq!(
            shanghai
                .delay_from(utc_time("2025-01-01T15:59:59Z"))
                .unwrap(),
            Duration::from_secs(1)
        );

        let every_sec = CronSchedule::parse("* * * * * *", "UTC").unwrap();
        let exact = UNIX_EPOCH + Duration::from_secs(1_735_689_600);
        assert_eq!(every_sec.delay_from(exact).unwrap(), Duration::from_secs(1));
        assert_eq!(
            every_sec
                .delay_from(exact + Duration::from_millis(500))
                .unwrap(),
            Duration::from_millis(500)
        );
        assert!(
            every_sec
                .delay_from(UNIX_EPOCH - Duration::from_secs(1))
                .is_err()
        );
    }
}
