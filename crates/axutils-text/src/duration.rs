//! 中文人类可读持续时间格式化，零第三方依赖。

/// 将秒数格式化为中文持续时间字符串，最大单位为天。
///
/// 从最高的非零单位开始显示直到秒；更高位为零的单位会被省略，一旦某个单位非零，
/// 其后所有更低位单位即使为零也会保留。输入 `0` 返回 `"0秒"`。
///
/// # Examples
///
/// ```
/// use axutils_text::duration;
///
/// assert_eq!(duration::seconds_to_human(0), "0秒");
/// assert_eq!(duration::seconds_to_human(90), "1分钟30秒");
/// assert_eq!(duration::seconds_to_human(3600), "1小时0分钟0秒");
/// assert_eq!(duration::seconds_to_human(90_061), "1天1小时1分钟1秒");
/// ```
#[must_use]
pub fn seconds_to_human(seconds: u64) -> String {
    if seconds == 0 {
        return "0秒".to_owned();
    }

    let days = seconds / 86_400;
    let hours = seconds / 3_600 % 24;
    let minutes = seconds / 60 % 60;
    let secs = seconds % 60;

    if days > 0 {
        format!("{days}天{hours}小时{minutes}分钟{secs}秒")
    } else if hours > 0 {
        format!("{hours}小时{minutes}分钟{secs}秒")
    } else if minutes > 0 {
        format!("{minutes}分钟{secs}秒")
    } else {
        format!("{secs}秒")
    }
}
