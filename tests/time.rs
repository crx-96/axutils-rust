#[cfg(all(feature = "chrono", feature = "time", feature = "jiff"))]
use axutils::time::{TimeFormatToken, TimeValueKind};
use axutils::{
    time::{TimeError, TimeFormatError, TimeZoneOffset},
    utils::TimeUtils,
};
#[cfg(all(feature = "chrono", feature = "time", feature = "jiff"))]
use jiff::civil;

#[test]
fn baseline_timestamps_and_send_sync_are_consistent() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TimeUtils>();
    assert_send_sync::<TimeZoneOffset>();
    assert_send_sync::<TimeError>();
    assert_send_sync::<TimeFormatError>();

    let (secs, millis, micros, nanos) = TimeUtils::try_timestamp().expect("system clock >= epoch");
    assert!(secs > 0);
    assert!(millis >= u128::from(secs) * 1_000);
    assert!(micros >= millis * 1_000);
    assert!(nanos >= micros * 1_000);

    let sec_only = TimeUtils::try_timestamp_seconds().unwrap();
    let milli_only = TimeUtils::try_timestamp_milliseconds().unwrap();
    let micro_only = TimeUtils::try_timestamp_microseconds().unwrap();
    let nano_only = TimeUtils::try_timestamp_nanoseconds().unwrap();
    assert!(sec_only >= secs);
    assert!(milli_only >= millis);
    assert!(micro_only >= micros);
    assert!(nano_only >= nanos);
}

#[cfg(all(feature = "chrono", feature = "time", feature = "jiff"))]
#[test]
fn chrono_time_and_jiff_backends_format_consistently() {
    let chrono_date = chrono::NaiveDate::from_ymd_opt(2026, 12, 24).unwrap();
    let chrono_dt = chrono_date.and_hms_milli_opt(9, 48, 41, 123).unwrap();

    let time_date = time::Date::from_calendar_date(2026, time::Month::December, 24).unwrap();
    let time_dt = time_date.with_hms_milli(9, 48, 41, 123).unwrap();

    let jiff_date = civil::date(2026, 12, 24);
    let jiff_dt = jiff_date.at(9, 48, 41, 123_000_000);

    // 默认日期与日期时间格式在三套后端下保持完全一致。
    assert_eq!(
        TimeUtils::format_date_chrono(chrono_date, None).unwrap(),
        "2026-12-24"
    );
    assert_eq!(
        TimeUtils::format_date_time(time_date, None).unwrap(),
        "2026-12-24"
    );
    assert_eq!(
        TimeUtils::format_date_jiff(jiff_date, None).unwrap(),
        "2026-12-24"
    );

    assert_eq!(
        TimeUtils::format_datetime_chrono(chrono_dt, None).unwrap(),
        "2026-12-24 09:48:41"
    );
    assert_eq!(
        TimeUtils::format_datetime_time(time_dt, None).unwrap(),
        "2026-12-24 09:48:41"
    );
    assert_eq!(
        TimeUtils::format_datetime_jiff(jiff_dt, None).unwrap(),
        "2026-12-24 09:48:41"
    );

    // 同一自定义模板与固定偏移（含默认 +08:00 与 UTC Z）在三套后端产生字节级一致输出。
    let template = "yyyy/MM/dd 'at' HH:mm:ss.SSS '' XXX";
    let custom_offset = TimeZoneOffset::from_seconds(19_815).unwrap();
    let expected = "2026/12/24 at 09:48:41.123 ' +05:30:15";
    assert_eq!(
        TimeUtils::format_datetime_with_offset_chrono(
            chrono_dt,
            Some(custom_offset),
            Some(template)
        )
        .unwrap(),
        expected
    );
    assert_eq!(
        TimeUtils::format_datetime_with_offset_time(time_dt, Some(custom_offset), Some(template))
            .unwrap(),
        expected
    );
    assert_eq!(
        TimeUtils::format_datetime_with_offset_jiff(jiff_dt, Some(custom_offset), Some(template))
            .unwrap(),
        expected
    );

    assert_eq!(
        TimeUtils::format_datetime_with_offset_chrono(chrono_dt, None, Some("XXX")).unwrap(),
        "+08:00"
    );
    assert_eq!(
        TimeUtils::format_datetime_with_offset_time(time_dt, None, Some("XXX")).unwrap(),
        "+08:00"
    );
    assert_eq!(
        TimeUtils::format_datetime_with_offset_jiff(jiff_dt, None, Some("XXX")).unwrap(),
        "+08:00"
    );
    assert_eq!(
        TimeUtils::format_datetime_with_offset_chrono(
            chrono_dt,
            Some(TimeZoneOffset::UTC),
            Some("XXX")
        )
        .unwrap(),
        "Z"
    );

    // 日期值传入时间 token 时三套后端返回完全相同的错误位置与分类。
    let expected_err = Err(TimeFormatError::TokenNotSupportedForValue {
        position: 11,
        token: TimeFormatToken::Hour,
        value_kind: TimeValueKind::Date,
    });
    assert_eq!(
        TimeUtils::format_date_chrono(chrono_date, Some("yyyy-MM-dd HH")),
        expected_err
    );
    assert_eq!(
        TimeUtils::format_date_time(time_date, Some("yyyy-MM-dd HH")),
        expected_err
    );
    assert_eq!(
        TimeUtils::format_date_jiff(jiff_date, Some("yyyy-MM-dd HH")),
        expected_err
    );
}
