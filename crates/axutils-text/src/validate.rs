//! 零依赖电子邮箱与手机号码格式校验（彻底移除 `regex`）。
//!
//! 启用 `phone` feature 后额外提供基于 `phonenumber` 与 32 字节栈写缓冲的严格 E.164
//! 国际手机号校验 `is_phone`。

#[cfg(feature = "phone")]
use std::fmt::{self, Write as _};

#[cfg(feature = "phone")]
use phonenumber::{self as phone, Type, metadata::DATABASE};

/// 严格邮箱校验允许的最大总字节长度（RFC 5321 路径上限）。
const EMAIL_MAX_LENGTH: usize = 254;

/// 严格邮箱校验允许的 local-part 最大字节长度。
const EMAIL_LOCAL_MAX_LENGTH: usize = 64;

/// 严格 E.164 国际手机号比对栈缓冲区容量（最长 `+` + 15 位数字，留足安全余量）。
#[cfg(feature = "phone")]
const E164_STACK_CAPACITY: usize = 32;

/// 32 字节栈写缓冲，消除 `phonenumber::PhoneNumber::to_string()` 的堆分配。
#[cfg(feature = "phone")]
struct StackE164Buffer {
    /// 定长 ASCII 字节存储区。
    bytes: [u8; E164_STACK_CAPACITY],
    /// 已写入字节数。
    len: usize,
}

#[cfg(feature = "phone")]
impl StackE164Buffer {
    /// 构造空的栈写缓冲。
    const fn new() -> Self {
        Self {
            bytes: [0; E164_STACK_CAPACITY],
            len: 0,
        }
    }

    /// 返回当前已写入的有效字节切片。
    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

#[cfg(feature = "phone")]
impl fmt::Write for StackE164Buffer {
    /// 仅当剩余容量足够时拷贝字节，否则返回格式化错误拒绝超长输出。
    fn write_str(&mut self, segment: &str) -> fmt::Result {
        let remaining = self.bytes.len().checked_sub(self.len).ok_or(fmt::Error)?;
        if segment.len() > remaining {
            return Err(fmt::Error);
        }
        let end = self.len + segment.len();
        self.bytes[self.len..end].copy_from_slice(segment.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// 校验字符串是否符合常见电子邮箱格式（零依赖等价旧版正则）。
///
/// 严格等价于旧正则 `r"^[^\s@.]+(?:\.[^\s@.]+)*@[^\s@.]+(?:\.[^\s@.]+)+$"`：
/// - 恰好包含一个 `@`；
/// - `local` 按 `.` 拆分为至少 1 段，`domain` 按 `.` 拆分为至少 2 段；
/// - 每段均非空且不含任意 Unicode `White_Space`（[`char::is_whitespace`]）。
///
/// # Examples
///
/// ```
/// use axutils_text::validate;
///
/// assert!(validate::is_email("user@example.com"));
/// assert!(validate::is_email("first.last+tag@example.co.uk"));
/// assert!(!validate::is_email("user@example"));
/// assert!(!validate::is_email("user\u{00A0}@example.com"));
/// ```
#[must_use]
pub fn is_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    if domain.contains('@') {
        return false;
    }

    is_non_empty_dot_segments(local, 1) && is_non_empty_dot_segments(domain, 2)
}

/// 检查按 `.` 拆分的每一段是否均非空、不含 Unicode 空白，且总段数达到 `min_segments`。
fn is_non_empty_dot_segments(part: &str, min_segments: usize) -> bool {
    let mut count = 0usize;
    for segment in part.split('.') {
        if segment.is_empty() || segment.chars().any(char::is_whitespace) {
            return false;
        }
        count += 1;
    }
    count >= min_segments
}

/// 校验字符串是否符合严格的 ASCII 电子邮箱格式（`dot-atom` 本地部分 + DNS 域名规则）。
///
/// 检查总长度 `<= 254`、local-part `<= 64`、域名标签 `1..=63` 字节且首尾为字母或数字、
/// 顶级域名至少 2 字母或为 `xn--` punycode 标签。不接受引号、注释、Unicode 本地部分或空白。
///
/// # Examples
///
/// ```
/// use axutils_text::validate;
///
/// assert!(validate::is_email_strict("user@example.com"));
/// assert!(validate::is_email_strict("user@sub.example.xn--fiqs8s"));
/// assert!(!validate::is_email_strict("用户@example.com"));
/// ```
#[must_use]
pub fn is_email_strict(value: &str) -> bool {
    if value.is_empty() || value.len() > EMAIL_MAX_LENGTH || !value.is_ascii() {
        return false;
    }

    // 首个 `@` 后的额外 `@` 会被域名标签字符白名单拒绝，无需重复扫描。
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || local.len() > EMAIL_LOCAL_MAX_LENGTH {
        return false;
    }

    is_strict_email_local(local) && is_strict_email_domain(domain)
}

/// 校验中国大陆 11 位手机号码格式（等价 `r"^1[3-9][0-9]{9}$"`）。
///
/// # Examples
///
/// ```
/// use axutils_text::validate;
///
/// assert!(validate::is_phone_cn("13812345678"));
/// assert!(!validate::is_phone_cn("12812345678"));
/// ```
#[must_use]
pub fn is_phone_cn(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 11
        && bytes[0] == b'1'
        && matches!(bytes[1], b'3'..=b'9')
        && bytes[2..].iter().all(u8::is_ascii_digit)
}

/// 校验严格 E.164 国际手机号码（启用 `phone` feature 后可用）。
///
/// 输入必须为 `+` 后接 1 至 15 位 ASCII 数字，仅接受元数据标记为 `Type::Mobile` 的有效号码，
/// 并通过 32 字节栈写缓冲零堆分配比对规范化 E.164 文本，拒绝含国内拨号前缀的伪等价输入。
///
/// # Examples
///
/// ```
/// use axutils_text::validate;
///
/// assert!(validate::is_phone("+8613812345678"));
/// assert!(!validate::is_phone("13812345678"));
/// assert!(!validate::is_phone("+86 13812345678"));
/// ```
#[cfg(feature = "phone")]
#[cfg_attr(docsrs, doc(cfg(feature = "phone")))]
#[must_use]
pub fn is_phone(value: &str) -> bool {
    let Some(digits) = value.strip_prefix('+') else {
        return false;
    };
    if digits.is_empty() || digits.len() > 15 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }

    let Ok(number) = phone::parse(None, value) else {
        return false;
    };
    if !number.is_valid() || number.number_type(&DATABASE) != Type::Mobile {
        return false;
    }

    let mut buffer = StackE164Buffer::new();
    write!(&mut buffer, "{number}").is_ok() && buffer.as_bytes() == value.as_bytes()
}

/// 校验严格邮箱 local-part 是否满足 `dot-atom` 字节规则。
fn is_strict_email_local(local: &str) -> bool {
    let bytes = local.as_bytes();
    if bytes.is_empty() {
        return false;
    }

    let mut expect_atom = true;
    for &byte in bytes {
        if byte == b'.' {
            if expect_atom {
                return false;
            }
            expect_atom = true;
        } else if is_strict_email_local_atom_byte(byte) {
            expect_atom = false;
        } else {
            return false;
        }
    }
    !expect_atom
}

/// 判断字节是否属于严格邮箱 local-part 允许的 `atext` 集合。
const fn is_strict_email_local_atom_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'/'
                | b'='
                | b'?'
                | b'^'
                | b'_'
                | b'`'
                | b'{'
                | b'|'
                | b'}'
                | b'~'
        )
}

/// 校验严格邮箱域名至少包含 2 个合法标签且顶级标签为纯字母或 `xn--` punycode。
fn is_strict_email_domain(domain: &str) -> bool {
    let mut label_count = 0usize;
    let mut top_level_label = "";

    for label in domain.split('.') {
        if !is_strict_email_domain_label(label) {
            return false;
        }
        label_count += 1;
        top_level_label = label;
    }

    label_count >= 2
        && top_level_label.len() >= 2
        && (top_level_label
            .bytes()
            .all(|byte| byte.is_ascii_alphabetic())
            || (top_level_label.len() > 4
                && top_level_label.as_bytes()[..4].eq_ignore_ascii_case(b"xn--")))
}

/// 校验单个域名标签长度在 `1..=63` 字节、首尾为字母或数字且内部仅含字母、数字或 `-`。
fn is_strict_email_domain_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    if bytes.is_empty() || bytes.len() > 63 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
}

/// 校验字符串是否为严格 36 字节连字符 UUID（`8-4-4-4-12` ASCII 十六进制格式）。
///
/// 接受大小写及混合大小写 ASCII 十六进制数字，严格拒绝无连字符、URN（`urn:uuid:...`）、
/// 花括号 GUID（`{...}`）、空白及非 ASCII 字符。
///
/// # Examples
///
/// ```
/// use axutils_text::validate;
///
/// assert!(validate::is_uuid_hyphenated("550e8400-e29b-41d4-a716-446655440000"));
/// assert!(validate::is_uuid_hyphenated("550E8400-E29B-41D4-A716-446655440000"));
/// assert!(!validate::is_uuid_hyphenated("550e8400e29b41d4a716446655440000"));
/// assert!(!validate::is_uuid_hyphenated("urn:uuid:550e8400-e29b-41d4-a716-446655440000"));
/// assert!(!validate::is_uuid_hyphenated("{550e8400-e29b-41d4-a716-446655440000}"));
/// ```
#[must_use]
pub fn is_uuid_hyphenated(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(index, &byte)| {
        if matches!(index, 8 | 13 | 18 | 23) {
            byte == b'-'
        } else {
            byte.is_ascii_hexdigit()
        }
    })
}

/// 判断字符串是否包含空字符 `U+0000`（`\0`）。
///
/// # Examples
///
/// ```
/// use axutils_text::validate;
///
/// assert!(validate::has_nul("abc\0def"));
/// assert!(!validate::has_nul("abcdef"));
/// ```
#[must_use]
pub fn has_nul(value: &str) -> bool {
    value.as_bytes().contains(&0)
}

/// 校验字符串既不包含 `U+0000`（`\0`），也不为空或纯 Unicode 空白。
///
/// 仅执行校验，不裁剪或改写输入文本。
///
/// # Examples
///
/// ```
/// use axutils_text::validate;
///
/// assert!(validate::is_nonblank_no_nul("hello"));
/// assert!(!validate::is_nonblank_no_nul(""));
/// assert!(!validate::is_nonblank_no_nul(" \t\u{00A0}"));
/// assert!(!validate::is_nonblank_no_nul("hello\0"));
/// ```
#[must_use]
pub fn is_nonblank_no_nul(value: &str) -> bool {
    !has_nul(value) && !value.trim().is_empty()
}

/// 校验 18 位中国大陆第二代居民身份证号码格式、公历出生日期与 ISO 7064 MOD 11-2 校验位。
///
/// 零第三方依赖，纯字节算术校验：
/// - 长度严格为 18 字节 ASCII；前 17 位为数字，末位为数字或 `X`/`x`；
/// - 第 1–2 位省级行政区代码首字节非 `0`，第 7–14 位为合法公历日期（含 4/100/400 闰年规则，
///   年份范围为 `1900..=2099`）；
/// - 按 GB 11643-1999 权重与校验码表核验末位校验码。
///
/// # Examples
///
/// ```
/// use axutils_text::validate;
///
/// assert!(validate::is_id_card_cn("11010519491231002X"));
/// assert!(validate::is_id_card_cn("11010519491231002x"));
/// assert!(!validate::is_id_card_cn("110105194912310021"));
/// assert!(!validate::is_id_card_cn("11010520230229002X"));
/// ```
#[must_use]
pub fn is_id_card_cn(value: &str) -> bool {
    /// GB 11643-1999 前 17 位加权因子。
    const WEIGHTS: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    /// 模 11 余数对应的第 18 位校验字符表（大写）。
    const CHECK_CODES: [u8; 11] = *b"10X98765432";

    let bytes = value.as_bytes();
    if bytes.len() != 18 || bytes[0] == b'0' {
        return false;
    }

    let mut weighted_sum = 0u32;
    for (idx, &byte) in bytes[..17].iter().enumerate() {
        if !byte.is_ascii_digit() {
            return false;
        }
        weighted_sum += u32::from(byte - b'0') * WEIGHTS[idx];
    }

    let year = (u32::from(bytes[6] - b'0') * 1000)
        + (u32::from(bytes[7] - b'0') * 100)
        + (u32::from(bytes[8] - b'0') * 10)
        + u32::from(bytes[9] - b'0');
    let month = (u32::from(bytes[10] - b'0') * 10) + u32::from(bytes[11] - b'0');
    let day = (u32::from(bytes[12] - b'0') * 10) + u32::from(bytes[13] - b'0');
    if !(1900..=2099).contains(&year) || !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) {
                29
            } else {
                28
            }
        }
        _ => return false,
    };
    if day > max_day {
        return false;
    }

    let expected = CHECK_CODES[(weighted_sum % 11) as usize];
    bytes[17].to_ascii_uppercase() == expected
}
