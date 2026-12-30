//! UTF-8 安全的字符区间脱敏与邮箱地址脱敏，零第三方依赖。

/// 无需堆分配即可容纳的脱敏区间数量上限。
const STACK_RANGES: usize = 8;

/// 按 Unicode 标量字符范围对字符串执行一段或多段脱敏。
///
/// `ranges` 中每一项都是零基、左闭右开的 `(start, end)` 字符范围（按 Unicode 标量值计数）。
/// 范围必须按升序排列、互不重叠、非空且不越界；任一范围无效或容量预留失败时返回 `None`。
/// `replacement` 为 `None` 时每段统一替换为 `"****"`；空范围列表返回原文拥有副本。
///
/// # Examples
///
/// ```
/// use axutils_text::mask;
///
/// assert_eq!(mask::mask("13812345678", &[(3, 7)], None), Some("138****5678".to_owned()));
/// assert_eq!(mask::mask("甲乙丙丁戊己", &[(1, 3), (4, 6)], Some("#")), Some("甲#丁#".to_owned()));
/// assert_eq!(mask::mask("abc", &[(2, 1)], None), None);
/// ```
#[must_use]
pub fn mask(value: &str, ranges: &[(usize, usize)], replacement: Option<&str>) -> Option<String> {
    if ranges.is_empty() {
        let mut output = String::new();
        output.try_reserve_exact(value.len()).ok()?;
        output.push_str(value);
        return Some(output);
    }

    let replacement = replacement.unwrap_or("****");
    if value.is_ascii() {
        // 纯 ASCII 输入字符索引与字节偏移一致，跳过 char_indices 扫描与临时区间缓冲。
        let mut previous_end = 0usize;
        let mut masked_bytes = 0usize;
        for &(start, end) in ranges {
            if start >= end || start < previous_end || end > value.len() {
                return None;
            }
            masked_bytes += end - start;
            previous_end = end;
        }
        let replacements_bytes = replacement.len().checked_mul(ranges.len())?;
        let output_capacity = (value.len() - masked_bytes).checked_add(replacements_bytes)?;
        let mut output = String::new();
        output.try_reserve_exact(output_capacity).ok()?;

        let mut copied_until = 0;
        for &(start, end) in ranges {
            output.push_str(&value[copied_until..start]);
            output.push_str(replacement);
            copied_until = end;
        }
        output.push_str(&value[copied_until..]);
        return Some(output);
    }

    // 多字节 UTF-8 路径：<= 8 段使用栈数组避免额外堆分配，超过 8 段按精确长度回退到 Vec。
    let mut stack_ranges = [(0usize, 0usize); STACK_RANGES];
    let mut heap_ranges = Vec::new();
    let use_stack = ranges.len() <= STACK_RANGES;
    if !use_stack {
        heap_ranges.try_reserve_exact(ranges.len()).ok()?;
    }

    let mut chars = value.char_indices().peekable();
    let mut char_pos = 0usize;
    let mut previous_end = 0usize;
    let mut masked_bytes = 0usize;
    for (idx, &(start, end)) in ranges.iter().enumerate() {
        if start >= end || start < previous_end {
            return None;
        }
        let start_delta = start - char_pos;
        if start_delta > 0 {
            chars.nth(start_delta - 1)?;
            char_pos = start;
        }
        let start_byte = chars.peek().map_or(value.len(), |&(offset, _)| offset);

        let end_delta = end - char_pos;
        chars.nth(end_delta - 1)?;
        char_pos = end;
        let end_byte = chars.peek().map_or(value.len(), |&(offset, _)| offset);

        masked_bytes += end_byte - start_byte;
        if use_stack {
            stack_ranges[idx] = (start_byte, end_byte);
        } else {
            heap_ranges.push((start_byte, end_byte));
        }
        previous_end = end;
    }

    let byte_ranges = if use_stack {
        &stack_ranges[..ranges.len()]
    } else {
        &heap_ranges[..]
    };

    let replacements_bytes = replacement.len().checked_mul(ranges.len())?;
    let output_capacity = (value.len() - masked_bytes).checked_add(replacements_bytes)?;
    let mut output = String::new();
    output.try_reserve_exact(output_capacity).ok()?;

    let mut copied_until = 0;
    for &(start_byte, end_byte) in byte_ranges {
        output.push_str(&value[copied_until..start_byte]);
        output.push_str(replacement);
        copied_until = end_byte;
    }
    output.push_str(&value[copied_until..]);
    Some(output)
}

/// 从指定字符位置开始对邮箱本地部分执行脱敏，域名保持原样。
///
/// 输入必须恰好包含一个 `@` 且本地部分和域名均非空。`start` 使用一基 Unicode 字符位置，
/// 默认为 `4`；传入 `0` 返回 `None`；本地部分字符数少于 `start` 时退回全部脱敏。
///
/// # Examples
///
/// ```
/// use axutils_text::mask;
///
/// assert_eq!(mask::mask_email("alice@example.com", None), Some("ali****@example.com".to_owned()));
/// assert_eq!(mask::mask_email("李雷@example.com", None), Some("****@example.com".to_owned()));
/// ```
#[must_use]
pub fn mask_email(email: &str, start: Option<usize>) -> Option<String> {
    let (local, domain) = email.split_once('@')?;
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return None;
    }

    let start_position = start.unwrap_or(4);
    if start_position == 0 {
        return None;
    }

    // 仅定位保留前缀的 UTF-8 字节边界；字符数不足时退回 0（全脱敏）。
    let prefix_len = local
        .char_indices()
        .nth(start_position - 1)
        .map_or(0, |(offset, _)| offset);
    let output_capacity = prefix_len.checked_add(5)?.checked_add(domain.len())?;
    let mut output = String::new();
    output.try_reserve_exact(output_capacity).ok()?;
    output.push_str(&local[..prefix_len]);
    output.push_str("****@");
    output.push_str(domain);
    Some(output)
}

/// 按 Unicode 标量值保留邮箱本地部分的首尾字符并替换中间段，域名保持原样。
///
/// 输入必须恰好包含一个 `@` 且本地部分和域名均非空。当本地部分 Unicode 标量值数量不超过
/// `keep_prefix + keep_suffix` 时，为避免首尾重叠或暴露完整本地名，退回将整个本地部分替换
/// 为 `replacement`（保证至少遮蔽一个字符）。
///
/// # Examples
///
/// ```
/// use axutils_text::mask;
///
/// assert_eq!(
///     mask::mask_email_with_parts("alice@example.com", 1, 1, "***"),
///     Some("a***e@example.com".to_owned())
/// );
/// assert_eq!(
///     mask::mask_email_with_parts("甲乙@example.com", 1, 1, "***"),
///     Some("***@example.com".to_owned())
/// );
/// assert_eq!(
///     mask::mask_email_with_parts("甲乙丙@example.com", 1, 1, "***"),
///     Some("甲***丙@example.com".to_owned())
/// );
/// ```
#[must_use]
pub fn mask_email_with_parts(
    email: &str,
    keep_prefix: usize,
    keep_suffix: usize,
    replacement: &str,
) -> Option<String> {
    let (local, domain) = email.split_once('@')?;
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return None;
    }

    let local_char_count = local.chars().count();
    let keep_total = keep_prefix.saturating_add(keep_suffix);
    // 严格要求 local_char_count > keep_prefix + keep_suffix，防止首尾重叠或整段明文暴露。
    let (prefix_end, suffix_start) = if local_char_count <= keep_total {
        (0, local.len())
    } else {
        let prefix_end = if keep_prefix == 0 {
            0
        } else {
            local
                .char_indices()
                .nth(keep_prefix)
                .map_or(local.len(), |(offset, _)| offset)
        };
        let suffix_start = if keep_suffix == 0 {
            local.len()
        } else {
            local
                .char_indices()
                .nth(local_char_count - keep_suffix)
                .map_or(local.len(), |(offset, _)| offset)
        };
        (prefix_end, suffix_start)
    };

    let prefix = &local[..prefix_end];
    let suffix = &local[suffix_start..];
    let output_capacity = prefix
        .len()
        .checked_add(replacement.len())?
        .checked_add(suffix.len())?
        .checked_add(1)?
        .checked_add(domain.len())?;
    let mut output = String::new();
    output.try_reserve_exact(output_capacity).ok()?;
    output.push_str(prefix);
    output.push_str(replacement);
    output.push_str(suffix);
    output.push('@');
    output.push_str(domain);
    Some(output)
}

/// 按 Unicode 标量值保留文本首尾指定字符数，将中间段替换为脱敏占位符。
///
/// 适用于手机号、身份证号、银行卡号或用户名等通用脱敏场景：
/// - `replacement` 为 `None` 时默认使用 `"****"`；
/// - 当输入为空串时返回空串副本；
/// - 当输入 Unicode 字符数不超过 `keep_prefix + keep_suffix` 时，为防止首尾重叠或明文原样暴露，
///   退回将整串替换为 `replacement`（保证至少遮蔽一个字符）。
///
/// # Examples
///
/// ```
/// use axutils_text::mask;
///
/// assert_eq!(mask::mask_keep_ends("13812345678", 3, 4, None), Some("138****5678".to_owned()));
/// assert_eq!(mask::mask_keep_ends("张小三", 1, 1, Some("*")), Some("张*三".to_owned()));
/// assert_eq!(mask::mask_keep_ends("张三", 1, 1, Some("*")), Some("*".to_owned()));
/// ```
#[must_use]
pub fn mask_keep_ends(
    value: &str,
    keep_prefix: usize,
    keep_suffix: usize,
    replacement: Option<&str>,
) -> Option<String> {
    if value.is_empty() {
        return Some(String::new());
    }
    let replacement = replacement.unwrap_or("****");
    let char_count = value.chars().count();
    let keep_total = keep_prefix.saturating_add(keep_suffix);
    let (prefix_end, suffix_start) = if char_count <= keep_total {
        (0, value.len())
    } else {
        let prefix_end = if keep_prefix == 0 {
            0
        } else {
            value
                .char_indices()
                .nth(keep_prefix)
                .map_or(value.len(), |(offset, _)| offset)
        };
        let suffix_start = if keep_suffix == 0 {
            value.len()
        } else {
            value
                .char_indices()
                .nth(char_count - keep_suffix)
                .map_or(value.len(), |(offset, _)| offset)
        };
        (prefix_end, suffix_start)
    };

    let prefix = &value[..prefix_end];
    let suffix = &value[suffix_start..];
    let capacity = prefix
        .len()
        .checked_add(replacement.len())?
        .checked_add(suffix.len())?;
    let mut output = String::new();
    output.try_reserve_exact(capacity).ok()?;
    output.push_str(prefix);
    output.push_str(replacement);
    output.push_str(suffix);
    Some(output)
}
