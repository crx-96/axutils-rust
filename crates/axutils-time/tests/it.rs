//! `axutils-time` 集成测试与跨后端 `proptest` 一致性验证。

use std::{
    collections::HashSet,
    error::Error as _,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axutils_core::error::{ErrorCategory, ErrorMeta};
use axutils_time::{
    DateTimeTemplate, TimeError, TimeFormatToken, TimeValueKind, TimeZoneOffset, UnixTimestamp,
};
use proptest::prelude::*;

#[test]
fn public_types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<UnixTimestamp>();
    assert_send_sync::<TimeZoneOffset>();
    assert_send_sync::<DateTimeTemplate>();
    assert_send_sync::<TimeError>();
    assert_send_sync::<TimeFormatToken>();
    assert_send_sync::<TimeValueKind>();
}

#[test]
fn unix_timestamp_now_and_unit_consistency() {
    let before = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time >= Unix epoch");
    let snap = UnixTimestamp::now().expect("system time >= Unix epoch");
    let after = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time >= Unix epoch");

    let secs = u128::from(snap.seconds());
    assert_eq!(snap.milliseconds() / 1_000, secs);
    assert_eq!(snap.microseconds() / 1_000_000, secs);
    assert_eq!(snap.nanoseconds() / 1_000_000_000, secs);
    assert!((before.as_secs()..=after.as_secs()).contains(&snap.seconds()));
    assert!((before.as_millis()..=after.as_millis()).contains(&snap.milliseconds()));
    assert!((before.as_micros()..=after.as_micros()).contains(&snap.microseconds()));
    assert!((before.as_nanos()..=after.as_nanos()).contains(&snap.nanoseconds()));

    assert!(UnixTimestamp::now_seconds().unwrap() >= snap.seconds());
    assert!(UnixTimestamp::now_milliseconds().unwrap() >= snap.milliseconds());
    assert!(UnixTimestamp::now_microseconds().unwrap() >= snap.microseconds());
    assert!(UnixTimestamp::now_nanoseconds().unwrap() >= snap.nanoseconds());
}

#[test]
fn unix_timestamp_epoch_and_conversions() {
    assert_eq!(UnixTimestamp::EPOCH.seconds(), 0);
    assert_eq!(UnixTimestamp::EPOCH.milliseconds(), 0);
    assert_eq!(UnixTimestamp::EPOCH.microseconds(), 0);
    assert_eq!(UnixTimestamp::EPOCH.nanoseconds(), 0);
    assert_eq!(UnixTimestamp::EPOCH.as_duration(), Duration::ZERO);

    let before_epoch = UNIX_EPOCH - Duration::from_secs(1);
    assert_eq!(
        UnixTimestamp::from_system_time(before_epoch),
        Err(TimeError::BeforeUnixEpoch)
    );
    assert_eq!(
        UnixTimestamp::try_from(before_epoch),
        Err(TimeError::BeforeUnixEpoch)
    );

    let at_epoch = UnixTimestamp::try_from(UNIX_EPOCH).unwrap();
    assert_eq!(at_epoch, UnixTimestamp::EPOCH);

    // Windows `FILETIME` 精度为 100ns，测试值取整百纳秒以保证跨平台往返一致。
    let duration = Duration::new(1_700_000_123, 987_654_300);
    let ts = UnixTimestamp::from(duration);
    assert_eq!(Duration::from(ts), duration);
    assert_eq!(ts.seconds(), 1_700_000_123);
    assert_eq!(ts.milliseconds(), 1_700_000_123_987);
    assert_eq!(ts.microseconds(), 1_700_000_123_987_654);
    assert_eq!(ts.nanoseconds(), 1_700_000_123_987_654_300);
    assert_eq!(
        UnixTimestamp::from_system_time(UNIX_EPOCH + duration).unwrap(),
        ts
    );

    // 任意纳秒精度在 `Duration` 往返路径中应完整保留。
    let exact_duration = Duration::new(1_700_000_123, 987_654_321);
    let exact_ts = UnixTimestamp::from(exact_duration);
    assert_eq!(exact_ts.nanoseconds(), 1_700_000_123_987_654_321);
    assert_eq!(exact_ts.as_duration(), exact_duration);
}

#[test]
fn time_error_meta_and_redaction_contracts() {
    let cases = [
        (
            TimeError::BeforeUnixEpoch,
            ErrorCategory::Internal,
            "time_before_unix_epoch",
            "system time is before the Unix epoch",
        ),
        (
            TimeError::OffsetHoursOutOfRange { hours: 99 },
            ErrorCategory::InvalidInput,
            "time_offset_hours_out_of_range",
            "fixed UTC offset hours are out of range",
        ),
        (
            TimeError::OffsetSecondsOutOfRange { seconds: -99_999 },
            ErrorCategory::InvalidInput,
            "time_offset_seconds_out_of_range",
            "fixed UTC offset seconds are out of range",
        ),
        (
            TimeError::UnclosedLiteral { position: 7 },
            ErrorCategory::InvalidInput,
            "time_unclosed_literal",
            "date template contains an unclosed literal",
        ),
        (
            TimeError::UnsupportedToken {
                position: 5,
                token: TimeFormatToken::UnknownAscii,
            },
            ErrorCategory::InvalidInput,
            "time_unsupported_token",
            "date template contains an unsupported token",
        ),
        (
            TimeError::TokenNotSupportedForValue {
                position: 3,
                token: TimeFormatToken::Offset,
                value_kind: TimeValueKind::DateTime,
            },
            ErrorCategory::InvalidInput,
            "time_token_not_supported",
            "date template token is unsupported for this value kind",
        ),
        (
            TimeError::UnsupportedLeapSecond,
            ErrorCategory::InvalidInput,
            "time_unsupported_leap_second",
            "Chrono leap-second values are unsupported",
        ),
    ];

    for (err, expected_category, expected_code, expected_display) in cases {
        assert_eq!(err.category(), expected_category);
        assert_eq!(err.error_code(), expected_code);
        assert!(!err.is_retryable());
        assert!(!err.is_timeout());
        assert!(err.source().is_none());
        assert_eq!(err.to_string(), expected_display);
    }
    // 确认 Display 不回显越界数值。
    let hours_msg = TimeError::OffsetHoursOutOfRange { hours: 99 }.to_string();
    assert!(!hours_msg.contains("99"));
    let secs_msg = TimeError::OffsetSecondsOutOfRange { seconds: -99_999 }.to_string();
    assert!(!secs_msg.contains("99999"));
}

#[test]
fn timezone_offset_bounds_constants_and_display() {
    assert_eq!(TimeZoneOffset::UTC.as_seconds(), 0);
    assert_eq!(TimeZoneOffset::UTC.to_string(), "Z");
    assert_eq!(TimeZoneOffset::DEFAULT.as_seconds(), 28_800);
    assert_eq!(TimeZoneOffset::default(), TimeZoneOffset::DEFAULT);
    assert_eq!(TimeZoneOffset::DEFAULT.to_string(), "+08:00");

    let const_offset: TimeZoneOffset = match TimeZoneOffset::from_hours(-5) {
        Ok(o) => o,
        Err(_) => panic!("valid offset"),
    };
    assert_eq!(const_offset.as_seconds(), -18_000);
    assert_eq!(const_offset.to_string(), "-05:00");
    assert_eq!(
        TimeZoneOffset::from_seconds(19_815).unwrap().to_string(),
        "+05:30:15"
    );
    assert_eq!(
        TimeZoneOffset::from_seconds(-86_399).unwrap().to_string(),
        "-23:59:59"
    );
    assert_eq!(
        TimeZoneOffset::from_seconds(86_399).unwrap().to_string(),
        "+23:59:59"
    );
    assert_eq!(
        TimeZoneOffset::from_hours(-23).unwrap().as_seconds(),
        -82_800
    );
    assert_eq!(TimeZoneOffset::from_hours(23).unwrap().as_seconds(), 82_800);

    let mut set = HashSet::new();
    set.insert(TimeZoneOffset::from_hours(8).unwrap());
    assert!(set.contains(&TimeZoneOffset::DEFAULT));

    for hours in [-24, i32::MIN, 24, i32::MAX] {
        assert_eq!(
            TimeZoneOffset::from_hours(hours),
            Err(TimeError::OffsetHoursOutOfRange { hours })
        );
    }
    for seconds in [-86_400, i32::MIN, 86_400, i32::MAX] {
        assert_eq!(
            TimeZoneOffset::from_seconds(seconds),
            Err(TimeError::OffsetSecondsOutOfRange { seconds })
        );
    }
}

#[test]
fn template_compile_validate_and_metadata() {
    let parsed: DateTimeTemplate = "yyyy-MM-dd 'at' HH:mm:ss.SSS XXX".parse().unwrap();
    assert!(parsed.requires_time());
    assert!(parsed.requires_offset());
    assert_eq!(
        parsed.validate_for(TimeValueKind::DateTimeWithOffset),
        Ok(())
    );
    assert_eq!(
        parsed.validate_for(TimeValueKind::DateTime),
        Err(TimeError::TokenNotSupportedForValue {
            position: 29,
            token: TimeFormatToken::Offset,
            value_kind: TimeValueKind::DateTime,
        })
    );
    assert_eq!(
        parsed.validate_for(TimeValueKind::Date),
        Err(TimeError::TokenNotSupportedForValue {
            position: 16,
            token: TimeFormatToken::Hour,
            value_kind: TimeValueKind::Date,
        })
    );

    // 全部静态 const 模板均可正常校验。
    assert!(!DateTimeTemplate::ISO_DATE.requires_time());
    assert!(!DateTimeTemplate::ISO_DATE.requires_offset());
    assert_eq!(
        DateTimeTemplate::ISO_DATE.validate_for(TimeValueKind::Date),
        Ok(())
    );
    assert!(DateTimeTemplate::ISO_DATETIME.requires_time());
    assert!(!DateTimeTemplate::ISO_DATETIME.requires_offset());
    assert_eq!(
        DateTimeTemplate::ISO_DATETIME.validate_for(TimeValueKind::DateTime),
        Ok(())
    );
    assert!(DateTimeTemplate::ISO_DATETIME_MILLIS.requires_time());
    assert!(DateTimeTemplate::RFC3339_SECONDS.requires_offset());
    assert!(DateTimeTemplate::RFC3339_MILLIS.requires_offset());
    assert!(!DateTimeTemplate::COMPACT_DATE.requires_time());
    assert!(DateTimeTemplate::COMPACT_DATETIME.requires_time());
    assert!(DateTimeTemplate::TIME_SECONDS.requires_time());
    assert!(DateTimeTemplate::TIME_MILLIS.requires_time());
    assert!(!DateTimeTemplate::OFFSET_ONLY.requires_time());
    assert!(DateTimeTemplate::OFFSET_ONLY.requires_offset());

    // 编译期语法错误位置校验（含多字节 UTF-8 前缀）。
    assert_eq!(
        DateTimeTemplate::compile("'"),
        Err(TimeError::UnclosedLiteral { position: 0 })
    );
    assert_eq!(
        DateTimeTemplate::compile("yyyy 'text"),
        Err(TimeError::UnclosedLiteral { position: 5 })
    );
    assert_eq!(
        DateTimeTemplate::compile("yyyy 'a''b"),
        Err(TimeError::UnclosedLiteral { position: 5 })
    );
    assert_eq!(
        DateTimeTemplate::compile("年Q"),
        Err(TimeError::UnsupportedToken {
            position: 3,
            token: TimeFormatToken::UnknownAscii,
        })
    );
    assert_eq!(
        DateTimeTemplate::compile("yyy"),
        Err(TimeError::UnsupportedToken {
            position: 0,
            token: TimeFormatToken::UnknownAscii,
        })
    );
}

#[cfg(feature = "chrono")]
#[test]
fn chrono_backend_formats_and_rejects_leap_second() {
    use axutils_time::{
        WithOffset, format_date, format_datetime, format_datetime_with_offset, format_option_date,
        format_option_datetime, format_option_datetime_with_offset,
    };
    use chrono::{FixedOffset, NaiveDate, NaiveDateTime};

    let date = NaiveDate::from_ymd_opt(12_000, 2, 29).unwrap();
    let dt = date.and_hms_nano_opt(0, 3, 4, 987_654_321).unwrap();
    let offset = TimeZoneOffset::from_seconds(-19_800).unwrap();
    let fixed_dt = dt
        .and_local_timezone(FixedOffset::east_opt(offset.as_seconds()).unwrap())
        .unwrap();

    assert_eq!(
        format_date(&date, &DateTimeTemplate::ISO_DATE).unwrap(),
        "12000-02-29"
    );
    assert_eq!(
        format_date(&date, &DateTimeTemplate::COMPACT_DATE).unwrap(),
        "120000229"
    );
    assert_eq!(
        format_option_date::<NaiveDate>(None, &DateTimeTemplate::ISO_DATE),
        None
    );
    assert_eq!(
        format_option_date(Some(&date), &DateTimeTemplate::ISO_DATE),
        Some("12000-02-29".to_owned())
    );
    assert_eq!(
        format_option_date(Some(&date), &DateTimeTemplate::ISO_DATETIME),
        None
    );

    assert_eq!(
        format_datetime(&dt, &DateTimeTemplate::ISO_DATETIME_MILLIS).unwrap(),
        "12000-02-29 00:03:04.987"
    );
    assert_eq!(
        format_datetime(&dt, &DateTimeTemplate::COMPACT_DATETIME).unwrap(),
        "120000229000304"
    );
    assert_eq!(
        format_datetime(&dt, &DateTimeTemplate::RFC3339_SECONDS),
        Err(TimeError::TokenNotSupportedForValue {
            position: 21,
            token: TimeFormatToken::Offset,
            value_kind: TimeValueKind::DateTime,
        })
    );
    assert_eq!(
        format_option_datetime(Some(&dt), &DateTimeTemplate::OFFSET_ONLY),
        None
    );
    assert_eq!(
        format_option_datetime::<NaiveDateTime>(None, &DateTimeTemplate::ISO_DATETIME),
        None
    );

    assert_eq!(
        format_datetime(&fixed_dt, &DateTimeTemplate::RFC3339_MILLIS).unwrap(),
        "12000-02-29T00:03:04.987-05:30"
    );
    let utc_dt = dt.and_utc();
    assert_eq!(
        format_datetime(&utc_dt, &DateTimeTemplate::RFC3339_SECONDS).unwrap(),
        "12000-02-29T00:03:04Z"
    );

    let wrapped = WithOffset::new(dt, offset);
    assert_eq!(*wrapped.value(), dt);
    assert_eq!(wrapped.offset(), offset);
    assert_eq!(
        format_datetime(&wrapped, &DateTimeTemplate::RFC3339_SECONDS).unwrap(),
        "12000-02-29T00:03:04-05:30"
    );
    assert_eq!(wrapped.into_inner(), dt);

    let default_wrapped = WithOffset::with_default_offset(dt);
    assert_eq!(
        format_datetime(&default_wrapped, &DateTimeTemplate::OFFSET_ONLY).unwrap(),
        "+08:00"
    );

    assert_eq!(
        format_datetime_with_offset(&dt, None, &DateTimeTemplate::RFC3339_SECONDS).unwrap(),
        "12000-02-29T00:03:04+08:00"
    );
    assert_eq!(
        format_datetime_with_offset(
            &fixed_dt,
            Some(TimeZoneOffset::UTC),
            &DateTimeTemplate::OFFSET_ONLY
        )
        .unwrap(),
        "Z"
    );
    assert_eq!(
        format_option_datetime_with_offset(Some(&dt), None, &DateTimeTemplate::OFFSET_ONLY),
        Some("+08:00".to_owned())
    );
    assert_eq!(
        format_option_datetime_with_offset::<NaiveDateTime>(
            None,
            None,
            &DateTimeTemplate::OFFSET_ONLY
        ),
        None
    );

    // 闰秒拒绝路径（NaiveDateTime 与 DateTime<Utc> 均覆盖）。
    let leap = NaiveDate::from_ymd_opt(2016, 12, 31)
        .unwrap()
        .and_hms_nano_opt(23, 59, 59, 1_000_000_000)
        .unwrap();
    assert_eq!(
        format_datetime(&leap, &DateTimeTemplate::ISO_DATETIME),
        Err(TimeError::UnsupportedLeapSecond)
    );
    assert_eq!(
        format_datetime(&leap.and_utc(), &DateTimeTemplate::RFC3339_SECONDS),
        Err(TimeError::UnsupportedLeapSecond)
    );
    assert_eq!(
        format_datetime_with_offset(
            &leap,
            Some(TimeZoneOffset::UTC),
            &DateTimeTemplate::ISO_DATETIME
        ),
        Err(TimeError::UnsupportedLeapSecond)
    );
    assert_eq!(
        format_datetime(
            &WithOffset::with_default_offset(leap),
            &DateTimeTemplate::ISO_DATETIME
        ),
        Err(TimeError::UnsupportedLeapSecond)
    );
}

#[cfg(feature = "time")]
#[test]
fn time_backend_formats_and_validates_offset_range() {
    use axutils_time::{
        format_date, format_datetime, format_datetime_with_offset, format_option_date,
        format_option_datetime, format_option_datetime_with_offset,
    };
    use time::{Date, Month, UtcOffset};

    let date = Date::from_calendar_date(-4, Month::February, 29).unwrap();
    let dt = date.with_hms_nano(0, 3, 4, 987_654_321).unwrap();
    assert_eq!(
        format_date(&date, &DateTimeTemplate::ISO_DATE).unwrap(),
        "-0004-02-29"
    );
    assert_eq!(
        format_option_date(Some(&date), &DateTimeTemplate::ISO_DATE),
        Some("-0004-02-29".to_owned())
    );
    assert_eq!(
        format_datetime(&dt, &DateTimeTemplate::ISO_DATETIME_MILLIS).unwrap(),
        "-0004-02-29 00:03:04.987"
    );
    assert_eq!(
        format_option_datetime(Some(&dt), &DateTimeTemplate::OFFSET_ONLY),
        None
    );
    assert_eq!(
        format_datetime_with_offset(&dt, None, &DateTimeTemplate::RFC3339_SECONDS).unwrap(),
        "-0004-02-29T00:03:04+08:00"
    );
    assert_eq!(
        format_option_datetime_with_offset(
            Some(&dt),
            Some(TimeZoneOffset::UTC),
            &DateTimeTemplate::OFFSET_ONLY,
        ),
        Some("Z".to_owned())
    );

    let offset_dt = dt.assume_offset(UtcOffset::from_whole_seconds(19_815).unwrap());
    assert_eq!(
        format_datetime(&offset_dt, &DateTimeTemplate::RFC3339_MILLIS).unwrap(),
        "-0004-02-29T00:03:04.987+05:30:15"
    );

    // `time::UtcOffset` 允许 ±25:59:59，确认超出 ±86_399 秒时按脱敏错误拒绝而非 panic。
    let oob_dt = dt.assume_offset(UtcOffset::from_hms(24, 0, 0).unwrap());
    assert_eq!(
        format_datetime(&oob_dt, &DateTimeTemplate::ISO_DATETIME),
        Err(TimeError::OffsetSecondsOutOfRange { seconds: 86_400 })
    );
}

#[cfg(feature = "jiff")]
#[test]
fn jiff_backend_formats_dates_and_datetimes() {
    use axutils_time::{
        format_date, format_datetime, format_datetime_with_offset, format_option_date,
        format_option_datetime, format_option_datetime_with_offset,
    };
    use jiff::civil;

    let date = civil::date(-4, 2, 29);
    let dt = date.at(0, 3, 4, 987_654_321);
    assert_eq!(
        format_date(&date, &DateTimeTemplate::ISO_DATE).unwrap(),
        "-0004-02-29"
    );
    assert_eq!(
        format_option_date(Some(&date), &DateTimeTemplate::ISO_DATE),
        Some("-0004-02-29".to_owned())
    );
    assert_eq!(
        format_datetime(&dt, &DateTimeTemplate::ISO_DATETIME_MILLIS).unwrap(),
        "-0004-02-29 00:03:04.987"
    );
    assert_eq!(
        format_option_datetime(Some(&dt), &DateTimeTemplate::OFFSET_ONLY),
        None
    );
    assert_eq!(
        format_datetime_with_offset(&dt, None, &DateTimeTemplate::RFC3339_SECONDS).unwrap(),
        "-0004-02-29T00:03:04+08:00"
    );
    assert_eq!(
        format_option_datetime_with_offset(
            Some(&dt),
            Some(TimeZoneOffset::from_seconds(19_815).unwrap()),
            &DateTimeTemplate::OFFSET_ONLY,
        ),
        Some("+05:30:15".to_owned())
    );
    assert_eq!(
        format_datetime(&dt, &DateTimeTemplate::TIME_SECONDS).unwrap(),
        "00:03:04"
    );
    assert_eq!(
        format_datetime(&dt, &DateTimeTemplate::TIME_MILLIS).unwrap(),
        "00:03:04.987"
    );
}

#[test]
fn empty_and_escaped_quote_templates() {
    let empty = DateTimeTemplate::compile("").unwrap();
    assert!(!empty.requires_time());
    assert!(!empty.requires_offset());
    assert_eq!(empty.validate_for(TimeValueKind::Date), Ok(()));

    let quoted = DateTimeTemplate::compile("''yyyy'' 'a''b'").unwrap();
    assert!(!quoted.requires_time());
    assert!(!quoted.requires_offset());
    assert_eq!(quoted.validate_for(TimeValueKind::Date), Ok(()));
}

proptest! {
    #[test]
    fn prop_unix_timestamp_duration_roundtrip(secs in 0u64..100_000_000_000u64, nanos in 0u32..1_000_000_000u32) {
        let duration = Duration::new(secs, nanos);
        let ts = UnixTimestamp::from_duration(duration);
        prop_assert_eq!(ts.as_duration(), duration);
        prop_assert_eq!(ts.seconds(), secs);
        prop_assert_eq!(ts.milliseconds() / 1_000, u128::from(secs));
        prop_assert_eq!(ts.microseconds() / 1_000_000, u128::from(secs));
        prop_assert_eq!(ts.nanoseconds() / 1_000_000_000, u128::from(secs));
    }

    #[test]
    fn prop_timezone_offset_seconds_validation(seconds in -100_000i32..=100_000i32) {
        let res = TimeZoneOffset::from_seconds(seconds);
        if (-86_399..=86_399).contains(&seconds) {
            let offset = res.unwrap();
            prop_assert_eq!(offset.as_seconds(), seconds);
            let s = offset.to_string();
            if seconds == 0 {
                prop_assert_eq!(s, "Z");
            } else {
                prop_assert!(s.starts_with('+') || s.starts_with('-'));
                if seconds % 60 == 0 {
                    prop_assert_eq!(s.len(), 6);
                } else {
                    prop_assert_eq!(s.len(), 9);
                }
            }
        } else {
            prop_assert_eq!(res, Err(TimeError::OffsetSecondsOutOfRange { seconds }));
        }
    }
}

#[cfg(all(feature = "chrono", feature = "time", feature = "jiff"))]
mod cross_backend_props {
    use axutils_time::{
        DateTimeTemplate, TimeError, TimeFormatToken, TimeValueKind, TimeZoneOffset, WithOffset,
        format_date, format_datetime, format_datetime_with_offset,
    };
    use chrono::{FixedOffset, NaiveDate};
    use jiff::civil;
    use proptest::prelude::*;
    use time::{Date as TimeDate, Month, UtcOffset};

    fn is_leap_year(year: i32) -> bool {
        (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
    }

    fn days_in_month(year: i32, month: u8) -> u8 {
        match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if is_leap_year(year) => 29,
            2 => 28,
            _ => unreachable!(),
        }
    }

    fn valid_ymd() -> impl Strategy<Value = (i32, u8, u8)> {
        (-9999i32..=9999i32, 1u8..=12u8).prop_flat_map(|(year, month)| {
            let max_day = days_in_month(year, month);
            (Just(year), Just(month), 1u8..=max_day)
        })
    }

    fn valid_template_str() -> impl Strategy<Value = String> {
        let piece = prop_oneof![
            Just("yyyy"),
            Just("MM"),
            Just("dd"),
            Just("HH"),
            Just("mm"),
            Just("ss"),
            Just("SSS"),
            Just("XXX"),
            Just("-"),
            Just(":"),
            Just(" "),
            Just("."),
            Just("''"),
            Just("'at'"),
            Just("'a''b'"),
            Just("年"),
            Just("月"),
            Just("日"),
        ];
        prop::collection::vec(piece, 0..=8).prop_map(|parts| parts.concat())
    }

    proptest! {
        #[test]
        fn prop_all_three_backends_format_dates_identically(
            (year, month, day) in valid_ymd(),
        ) {
            let chrono_date = NaiveDate::from_ymd_opt(year, u32::from(month), u32::from(day)).unwrap();
            let time_month = Month::try_from(month).unwrap();
            let time_date = TimeDate::from_calendar_date(year, time_month, day).unwrap();
            let jiff_date = civil::date(year as i16, month as i8, day as i8);

            for tpl in [
                &DateTimeTemplate::ISO_DATE,
                &DateTimeTemplate::COMPACT_DATE,
            ] {
                let c = format_date(&chrono_date, tpl);
                let t = format_date(&time_date, tpl);
                let j = format_date(&jiff_date, tpl);
                prop_assert_eq!(&c, &t);
                prop_assert_eq!(&t, &j);
            }

            let c_dyn = DateTimeTemplate::compile("yyyy-MM-dd").unwrap();
            prop_assert_eq!(
                format_date(&chrono_date, &c_dyn),
                format_date(&chrono_date, &DateTimeTemplate::ISO_DATE)
            );
            let bad = DateTimeTemplate::compile("yyyy-MM-dd HH").unwrap();
            let expected_err = Err(TimeError::TokenNotSupportedForValue {
                position: 11,
                token: TimeFormatToken::Hour,
                value_kind: TimeValueKind::Date,
            });
            prop_assert_eq!(format_date(&chrono_date, &bad), expected_err.clone());
            prop_assert_eq!(format_date(&time_date, &bad), expected_err.clone());
            prop_assert_eq!(format_date(&jiff_date, &bad), expected_err);
        }

        #[test]
        fn prop_all_three_backends_format_datetimes_and_offsets_identically(
            (year, month, day) in valid_ymd(),
            hour in 0u8..=23u8,
            minute in 0u8..=59u8,
            second in 0u8..=59u8,
            nanos in 0u32..1_000_000_000u32,
            offset_secs in -86_399i32..=86_399i32,
            pattern in valid_template_str(),
        ) {
            let tpl = DateTimeTemplate::compile(&pattern).unwrap();
            let offset = TimeZoneOffset::from_seconds(offset_secs).unwrap();

            let chrono_date = NaiveDate::from_ymd_opt(year, u32::from(month), u32::from(day)).unwrap();
            let chrono_dt = chrono_date
                .and_hms_nano_opt(u32::from(hour), u32::from(minute), u32::from(second), nanos)
                .unwrap();
            let chrono_off = chrono_dt
                .and_local_timezone(FixedOffset::east_opt(offset_secs).unwrap())
                .unwrap();

            let time_month = Month::try_from(month).unwrap();
            let time_date = TimeDate::from_calendar_date(year, time_month, day).unwrap();
            let time_dt = time_date.with_hms_nano(hour, minute, second, nanos).unwrap();
            let time_off = time_dt.assume_offset(UtcOffset::from_whole_seconds(offset_secs).unwrap());

            let jiff_dt = civil::date(year as i16, month as i8, day as i8).at(
                hour as i8,
                minute as i8,
                second as i8,
                nanos as i32,
            );
            let jiff_off = WithOffset::new(jiff_dt, offset);

            // 无偏移日期时间三后端一致性（包含模板不含 XXX 成功与含 XXX 报错一致）。
            let c_naive = format_datetime(&chrono_dt, &tpl);
            let t_naive = format_datetime(&time_dt, &tpl);
            let j_naive = format_datetime(&jiff_dt, &tpl);
            prop_assert_eq!(&c_naive, &t_naive);
            prop_assert_eq!(&t_naive, &j_naive);

            // 带固定偏移日期时间三后端一致性。
            let c_with = format_datetime(&chrono_off, &tpl);
            let t_with = format_datetime(&time_off, &tpl);
            let j_with = format_datetime(&jiff_off, &tpl);
            prop_assert_eq!(&c_with, &t_with);
            prop_assert_eq!(&t_with, &j_with);

            // format_datetime_with_offset 显式覆盖路径三后端一致性。
            let c_ovr = format_datetime_with_offset(&chrono_dt, Some(offset), &tpl);
            let t_ovr = format_datetime_with_offset(&time_dt, Some(offset), &tpl);
            let j_ovr = format_datetime_with_offset(&jiff_dt, Some(offset), &tpl);
            prop_assert_eq!(&c_ovr, &t_ovr);
            prop_assert_eq!(&t_ovr, &j_ovr);
            prop_assert_eq!(&c_with, &c_ovr);
        }

        #[test]
        fn prop_static_const_templates_match_compiled_equivalents(
            (year, month, day) in valid_ymd(),
            hour in 0u8..=23u8,
            minute in 0u8..=59u8,
            second in 0u8..=59u8,
            nanos in 0u32..1_000_000_000u32,
            offset_secs in -86_399i32..=86_399i32,
        ) {
            let offset = TimeZoneOffset::from_seconds(offset_secs).unwrap();
            let dt = civil::date(year as i16, month as i8, day as i8).at(
                hour as i8,
                minute as i8,
                second as i8,
                nanos as i32,
            );
            let wrapped = WithOffset::new(dt, offset);

            let pairs = [
                (&DateTimeTemplate::ISO_DATE, "yyyy-MM-dd"),
                (&DateTimeTemplate::ISO_DATETIME, "yyyy-MM-dd HH:mm:ss"),
                (&DateTimeTemplate::ISO_DATETIME_MILLIS, "yyyy-MM-dd HH:mm:ss.SSS"),
                (&DateTimeTemplate::RFC3339_SECONDS, "yyyy-MM-dd'T'HH:mm:ssXXX"),
                (&DateTimeTemplate::RFC3339_MILLIS, "yyyy-MM-dd'T'HH:mm:ss.SSSXXX"),
                (&DateTimeTemplate::COMPACT_DATE, "yyyyMMdd"),
                (&DateTimeTemplate::COMPACT_DATETIME, "yyyyMMddHHmmss"),
                (&DateTimeTemplate::TIME_SECONDS, "HH:mm:ss"),
                (&DateTimeTemplate::TIME_MILLIS, "HH:mm:ss.SSS"),
                (&DateTimeTemplate::OFFSET_ONLY, "XXX"),
            ];
            for (static_tpl, pattern) in pairs {
                let dynamic_tpl = DateTimeTemplate::compile(pattern).unwrap();
                prop_assert_eq!(
                    format_datetime(&wrapped, static_tpl),
                    format_datetime(&wrapped, &dynamic_tpl)
                );
            }
        }
    }
}

#[test]
fn unix_format_iso_date_and_checked_timestamp_helpers() {
    use std::time::Duration;

    use axutils_core::error::{ErrorCategory, ErrorMeta};
    use axutils_time::{
        DateTimeTemplate, TimeError, TimeZoneOffset, UnixTimestamp, format_unix_micros,
        format_unix_millis, format_unix_seconds, is_valid_iso_date,
    };

    // 纪元零点与固定偏移换算
    assert_eq!(
        format_unix_seconds(0, TimeZoneOffset::UTC, &DateTimeTemplate::ISO_DATETIME).unwrap(),
        "1970-01-01 00:00:00"
    );
    assert_eq!(
        format_unix_seconds(
            0,
            TimeZoneOffset::DEFAULT,
            &DateTimeTemplate::RFC3339_SECONDS
        )
        .unwrap(),
        "1970-01-01T08:00:00+08:00"
    );
    let minus_12 = TimeZoneOffset::from_hours(-12).unwrap();
    assert_eq!(
        format_unix_seconds(0, minus_12, &DateTimeTemplate::ISO_DATETIME).unwrap(),
        "1969-12-31 12:00:00"
    );

    // 负时间戳欧几里得除法边界（向负无穷取整）
    assert_eq!(
        format_unix_micros(
            -1,
            TimeZoneOffset::UTC,
            &DateTimeTemplate::ISO_DATETIME_MILLIS
        )
        .unwrap(),
        "1969-12-31 23:59:59.999"
    );
    assert_eq!(
        format_unix_micros(
            -1_000_000,
            TimeZoneOffset::UTC,
            &DateTimeTemplate::ISO_DATETIME_MILLIS
        )
        .unwrap(),
        "1969-12-31 23:59:59.000"
    );
    assert_eq!(
        format_unix_millis(
            -1,
            TimeZoneOffset::UTC,
            &DateTimeTemplate::ISO_DATETIME_MILLIS
        )
        .unwrap(),
        "1969-12-31 23:59:59.999"
    );

    // 闰年、世纪平年、世纪闰年边界
    // 2024-02-29 00:00:00 UTC = 1709164800
    assert_eq!(
        format_unix_seconds(
            1_709_164_800,
            TimeZoneOffset::UTC,
            &DateTimeTemplate::ISO_DATE
        )
        .unwrap(),
        "2024-02-29"
    );
    // 2000-02-29 00:00:00 UTC = 951782400
    assert_eq!(
        format_unix_seconds(
            951_782_400,
            TimeZoneOffset::UTC,
            &DateTimeTemplate::ISO_DATE
        )
        .unwrap(),
        "2000-02-29"
    );
    // 1900-02-28 23:59:59 UTC = -2203891201；+1s 为 1900-03-01 00:00:00 UTC
    assert_eq!(
        format_unix_seconds(
            -2_203_891_201,
            TimeZoneOffset::UTC,
            &DateTimeTemplate::ISO_DATETIME
        )
        .unwrap(),
        "1900-02-28 23:59:59"
    );
    assert_eq!(
        format_unix_seconds(
            -2_203_891_200,
            TimeZoneOffset::UTC,
            &DateTimeTemplate::ISO_DATETIME
        )
        .unwrap(),
        "1900-03-01 00:00:00"
    );

    // 极值不 panic，返回 TimestampOutOfRange
    for err in [
        format_unix_seconds(
            i64::MIN,
            TimeZoneOffset::UTC,
            &DateTimeTemplate::ISO_DATETIME,
        )
        .unwrap_err(),
        format_unix_seconds(
            i64::MAX,
            TimeZoneOffset::UTC,
            &DateTimeTemplate::ISO_DATETIME,
        )
        .unwrap_err(),
        format_unix_millis(
            i64::MIN,
            TimeZoneOffset::UTC,
            &DateTimeTemplate::ISO_DATETIME,
        )
        .unwrap_err(),
        format_unix_millis(
            i64::MAX,
            TimeZoneOffset::UTC,
            &DateTimeTemplate::ISO_DATETIME,
        )
        .unwrap_err(),
    ] {
        assert_eq!(err, TimeError::TimestampOutOfRange);
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert_eq!(err.error_code(), "time_timestamp_out_of_range");
    }

    // 公历 ISO 日期校验
    for valid in [
        "0001-01-01",
        "2024-02-29",
        "2000-02-29",
        "1900-02-28",
        "9999-12-31",
    ] {
        assert!(is_valid_iso_date(valid), "expected valid: {valid}");
    }
    for invalid in [
        "",
        "0000-01-01",
        "2023-02-29",
        "1900-02-29",
        "2024-04-31",
        "2024-00-10",
        "2024-13-01",
        "2024-01-00",
        " 2024-01-01",
        "2024-01-01 ",
        "2024/01/01",
        "２０２４-01-01",
    ] {
        assert!(!is_valid_iso_date(invalid), "expected invalid: {invalid}");
    }

    // UnixTimestamp 安全加法与 u64 毫秒转换
    let ts = UnixTimestamp::from_duration(Duration::new(1_700_000_000, 123_456_789));
    let added = ts.checked_add_seconds(3600).unwrap();
    assert_eq!(added.seconds(), 1_700_003_600);
    assert_eq!(added.nanoseconds() % 1_000_000_000, 123_456_789);
    assert_eq!(added.milliseconds_u64(), Some(1_700_003_600_123));
    assert_eq!(ts.checked_add_seconds(u64::MAX), None);
    assert_eq!(
        UnixTimestamp::from_duration(Duration::MAX).milliseconds_u64(),
        None
    );
}

#[cfg(feature = "time")]
#[test]
fn unix_format_matches_time_crate_across_boundaries() {
    use axutils_time::{DateTimeTemplate, TimeZoneOffset, format_datetime, format_unix_micros};
    use time::{OffsetDateTime, UtcOffset};

    let offsets = [
        (TimeZoneOffset::UTC, UtcOffset::UTC),
        (
            TimeZoneOffset::DEFAULT,
            UtcOffset::from_hms(8, 0, 0).unwrap(),
        ),
        (
            TimeZoneOffset::from_hours(-12).unwrap(),
            UtcOffset::from_hms(-12, 0, 0).unwrap(),
        ),
        (
            TimeZoneOffset::from_seconds(5 * 3600 + 30 * 60).unwrap(),
            UtcOffset::from_hms(5, 30, 0).unwrap(),
        ),
    ];
    let samples: [i64; 9] = [
        -2_203_891_201_000_000,
        -1_000_000,
        -1_001,
        -1,
        0,
        1_000,
        951_782_400_123_000,
        1_709_164_799_999_999,
        1_709_164_800_000_000,
    ];

    for (ax_off, time_off) in offsets {
        for micros in samples {
            let actual =
                format_unix_micros(micros, ax_off, &DateTimeTemplate::RFC3339_MILLIS).unwrap();
            let odt = OffsetDateTime::from_unix_timestamp_nanos(i128::from(micros) * 1_000)
                .unwrap()
                .to_offset(time_off);
            let expected = format_datetime(&odt, &DateTimeTemplate::RFC3339_MILLIS).unwrap();
            assert_eq!(actual, expected, "micros={micros}, offset={ax_off:?}");
        }
    }
}

#[test]
fn parse_rfc3339_checked_sub_elapsed_and_offset_hm() {
    use std::time::Duration;

    use axutils_core::error::{ErrorCategory, ErrorMeta};
    use axutils_time::{
        DateTimeTemplate, TimeError, TimeZoneOffset, UnixTimestamp, format_unix_millis,
        parse_rfc3339_unix_millis, parse_rfc3339_unix_seconds,
    };

    // RFC 3339 正常解析与往返（含正负时间戳、小写 t/z、半小时偏移、1-9 位小数秒）。
    assert_eq!(
        parse_rfc3339_unix_seconds("1970-01-01T00:00:00Z").unwrap(),
        0
    );
    assert_eq!(
        parse_rfc3339_unix_seconds("1970-01-01t08:00:00+08:00").unwrap(),
        0
    );
    assert_eq!(
        parse_rfc3339_unix_seconds("1970-01-01T00:00:00z").unwrap(),
        0
    );
    assert_eq!(
        parse_rfc3339_unix_millis("1970-01-01T00:00:00.5Z").unwrap(),
        500
    );
    assert_eq!(
        parse_rfc3339_unix_millis("1970-01-01T00:00:00.05Z").unwrap(),
        50
    );
    assert_eq!(
        parse_rfc3339_unix_millis("1970-01-01T00:00:00.123456789Z").unwrap(),
        123
    );
    assert_eq!(
        parse_rfc3339_unix_seconds("1969-12-31T23:59:59.500Z").unwrap(),
        -1
    );
    assert_eq!(
        parse_rfc3339_unix_millis("1969-12-31T23:59:59.999Z").unwrap(),
        -1
    );
    assert_eq!(
        parse_rfc3339_unix_seconds("2024-02-29T05:30:00+05:30").unwrap(),
        1_709_164_800
    );

    for millis in [-2_203_891_201_000_i64, -1_001, -1, 0, 1, 1_709_164_800_987] {
        for off in [
            TimeZoneOffset::UTC,
            TimeZoneOffset::DEFAULT,
            TimeZoneOffset::from_hm(5, 30).unwrap(),
            TimeZoneOffset::from_hm(-3, -30).unwrap(),
        ] {
            let text = format_unix_millis(millis, off, &DateTimeTemplate::RFC3339_MILLIS).unwrap();
            assert_eq!(parse_rfc3339_unix_millis(&text).unwrap(), millis);
        }
    }

    // 非法 RFC 3339 拒绝与错误元数据检查。
    for invalid in [
        "",
        "1970-01-01 00:00:00Z",
        "1970-01-01T00:00:00",
        "1970-01-01T00:00:00.Z",
        "1970-01-01T00:00:00.1234567890Z",
        "2023-02-29T00:00:00Z",
        "1970-01-01T24:00:00Z",
        "1970-01-01T00:60:00Z",
        "1970-01-01T00:00:60Z",
        "1970-01-01T00:00:00+24:00",
        "1970-01-01T00:00:00+00:60",
        "1970-01-01T00:00:00Z ",
    ] {
        let err = parse_rfc3339_unix_millis(invalid).unwrap_err();
        assert_eq!(err, TimeError::InvalidRfc3339, "input={invalid}");
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert_eq!(err.error_code(), "time_invalid_rfc3339");
        assert!(!err.to_string().contains(invalid) || invalid.is_empty());
    }

    // TimeZoneOffset::from_hm 正负与冲突校验。
    assert_eq!(TimeZoneOffset::from_hm(5, 30).unwrap().as_seconds(), 19_800);
    assert_eq!(
        TimeZoneOffset::from_hm(-3, -30).unwrap().as_seconds(),
        -12_600
    );
    assert_eq!(
        TimeZoneOffset::from_hm(0, -30).unwrap().as_seconds(),
        -1_800
    );
    assert!(matches!(
        TimeZoneOffset::from_hm(24, 0),
        Err(TimeError::OffsetHoursOutOfRange { hours: 24 })
    ));
    assert!(matches!(
        TimeZoneOffset::from_hm(-3, 30),
        Err(TimeError::OffsetSecondsOutOfRange { .. })
    ));
    assert!(matches!(
        TimeZoneOffset::from_hm(3, -30),
        Err(TimeError::OffsetSecondsOutOfRange { .. })
    ));
    assert!(matches!(
        TimeZoneOffset::from_hm(0, 60),
        Err(TimeError::OffsetSecondsOutOfRange { .. })
    ));

    // UnixTimestamp::checked_sub_seconds & elapsed_since。
    let start = UnixTimestamp::from_duration(Duration::new(100, 250_000_000));
    let end = UnixTimestamp::from_duration(Duration::new(160, 750_000_000));
    assert_eq!(
        end.checked_sub_seconds(60).unwrap().as_duration(),
        Duration::new(100, 750_000_000)
    );
    assert_eq!(start.checked_sub_seconds(101), None);
    assert_eq!(
        end.elapsed_since(start),
        Some(Duration::new(60, 500_000_000))
    );
    assert_eq!(start.elapsed_since(end), None);
}
