# 时间戳、固定偏移与预编译模板 (`axutils::time`)

`axutils::time` 默认零外部第三方依赖，提供具名 `UnixTimestamp`、`TimeZoneOffset` 与
`const` 预编译 `DateTimeTemplate`；按需启用 `chrono`、`time` 或 `jiff` feature 即可通过
统一 `FormattableDate` / `FormattableDateTime` 特征格式化三大生态日期时间类型。

## 零依赖时间戳与固定偏移

<!-- axutils-example: features=[] -->
```rust
use axutils::time::{DateTimeTemplate, TimeError, TimeZoneOffset, UnixTimestamp};

fn main() -> Result<(), TimeError> {
    let now = UnixTimestamp::now()?;
    let _millis: u128 = now.milliseconds();
    let offset = TimeZoneOffset::from_hours(8)?;
    assert_eq!(offset.as_seconds(), 8 * 3600);
    let _tpl = DateTimeTemplate::RFC3339_SECONDS;
    Ok(())
}
```

## 配合 `jiff` 格式化日期时间

<!-- axutils-example: features=[jiff] deps=[jiff] -->
```rust
use axutils::time::{DateTimeTemplate, TimeError, TimeZoneOffset, format_datetime_with_offset};
use jiff::civil::DateTime;

fn main() -> Result<(), TimeError> {
    let dt = DateTime::constant(2026, 12, 25, 9, 30, 0, 0);
    let offset = TimeZoneOffset::from_hours(8)?;
    let formatted = format_datetime_with_offset(&dt, Some(offset), &DateTimeTemplate::RFC3339_SECONDS)?;
    assert_eq!(formatted, "2026-12-25T09:30:00+08:00");
    Ok(())
}
```
