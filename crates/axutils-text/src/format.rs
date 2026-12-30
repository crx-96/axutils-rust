//! 默认可用的 HTML 字符转义、Unicode 安全截断与非递归字面标记替换，零第三方依赖。

use std::borrow::Cow;

/// 将 HTML 文本及引号包围属性值中的 5 类特殊字符转义为对应实体。
///
/// 采用字节整段切片快路径：直接扫描 `value.as_bytes()` 查找 `&`、`<`、`>`、`"`、`'`（均为单字节
/// ASCII，不可能出现在多字节 UTF-8 续字节中）。若整串不含特殊字符，直接单次拷贝返回；命中后按
/// 整段切片批量写入输出，避免逐字符分派开销。
///
/// 注意：本函数不是 HTML 清洗器，不校验标签、属性或 URL 协议；已有实体中的 `&` 也会再次转义。
///
/// # Examples
///
/// ```
/// use axutils_text::format;
///
/// assert_eq!(format::escape_html("中文<&>\"'"), "中文&lt;&amp;&gt;&quot;&#39;");
/// assert_eq!(format::escape_html("纯文本无需转义"), "纯文本无需转义");
/// ```
#[must_use]
pub fn escape_html(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = String::new();
    let mut copied = 0;

    for (index, &byte) in bytes.iter().enumerate() {
        let escaped = match byte {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#39;",
            _ => continue,
        };
        if output.is_empty() {
            // 仅在首次命中特殊字符时按略大于原文的容量延迟分配，无转义输入走单次拷贝快路径。
            output.reserve(value.len().saturating_add(4));
        }
        output.push_str(&value[copied..index]);
        output.push_str(escaped);
        copied = index + 1;
    }

    if copied == 0 {
        return value.to_owned();
    }
    output.push_str(&value[copied..]);
    output
}

/// 按借用的 `(字面标记, 替换值)` 表对原文执行一次从左到右的非递归替换。
///
/// 总是先处理原文中最早匹配的位置；多个非空标记在同一位置匹配时，优先使用表中靠前的一项，
/// 不优先选择更长标记。匹配成功后跳过已消费区间，替换值永远不会再次作为原文扫描。
/// 空标记被忽略，空替换值会删除匹配文本；空输入或无命中返回原文的拥有副本。
///
/// # Examples
///
/// ```
/// use axutils_text::format;
///
/// assert_eq!(
///     format::replace_placeholders(
///         "你好，{name}！{unknown}",
///         &[("{name}", "{other}"), ("{other}", "不递归展开")],
///     ),
///     "你好，{other}！{unknown}",
/// );
/// ```
#[must_use]
pub fn replace_placeholders(template: &str, replacements: &[(&str, &str)]) -> String {
    if template.is_empty() || replacements.is_empty() {
        return template.to_owned();
    }

    // 256 字节首字节位图快速跳过绝不可能命中任何非空标记起点的字节。
    let mut first_bytes = [false; 256];
    let mut has_non_empty = false;
    for &(marker, _) in replacements {
        if let Some(&first) = marker.as_bytes().first() {
            first_bytes[first as usize] = true;
            has_non_empty = true;
        }
    }
    if !has_non_empty {
        return template.to_owned();
    }

    let bytes = template.as_bytes();
    let mut output = String::new();
    let mut copied = 0;
    let mut index = 0;

    while index < bytes.len() {
        if !first_bytes[bytes[index] as usize] {
            index += 1;
            continue;
        }
        if let Some(&(marker, value)) = replacements
            .iter()
            .find(|(marker, _)| !marker.is_empty() && bytes[index..].starts_with(marker.as_bytes()))
        {
            if copied == 0 {
                output.reserve(template.len());
            }
            output.push_str(&template[copied..index]);
            output.push_str(value);
            index += marker.len();
            copied = index;
            continue;
        }
        index += 1;
    }

    if copied == 0 {
        return template.to_owned();
    }
    output.push_str(&template[copied..]);
    output
}

/// 按 Unicode 标量值（`char`）上限安全截断文本并在发生截断时附加省略号 `ellipsis`。
///
/// - 当原文字符数 `<= max_chars` 时零堆分配，直接返回 `Cow::Borrowed(value)`；
/// - 当原文超出 `max_chars` 时，精确保留前 `max_chars` 个 Unicode 标量值并拼接 `ellipsis`
///   （不会在多字节 UTF-8 字符中间切分，也不会对 `max_chars == 0` panic）。
///
/// # Examples
///
/// ```
/// use std::borrow::Cow;
/// use axutils_text::format;
///
/// assert_eq!(format::truncate_chars("你好世界", 4, "..."), Cow::Borrowed("你好世界"));
/// assert_eq!(format::truncate_chars("你好世界", 2, "..."), Cow::<str>::Owned("你好...".into()));
/// assert_eq!(format::truncate_chars("hello", 0, "…"), Cow::<str>::Owned("…".into()));
/// ```
#[must_use]
pub fn truncate_chars<'a>(value: &'a str, max_chars: usize, ellipsis: &str) -> Cow<'a, str> {
    let Some((cut_byte, _)) = value.char_indices().nth(max_chars) else {
        return Cow::Borrowed(value);
    };
    let mut output = String::with_capacity(cut_byte.saturating_add(ellipsis.len()));
    output.push_str(&value[..cut_byte]);
    output.push_str(ellipsis);
    Cow::Owned(output)
}
