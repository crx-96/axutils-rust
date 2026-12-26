//! UUID 标准小写连字符格式的栈缓冲编码与解析（启用 `uuid` feature 后可用）。
//!
//! 保持零密码学依赖与默认 `uuid` 的 `std` 特性边界，提供解析与零堆分配格式化能力。

use std::fmt;

use uuid::{Error as UuidError, Uuid};

/// 标准小写连字符 UUID 文本固定长度（`8-4-4-4-12`）。
const HYPHENATED_LEN: usize = 36;

/// 调用方持有的 UUID 标准小写连字符格式栈缓冲区。
///
/// 内部固定保存 36 字节，不拥有堆资源；[`uuid_to_str`] 返回的切片借用此缓冲区，
/// 在下一次可变使用前有效。`Debug` 实现仅打印类型名，不输出残留字节。
pub struct UuidBuffer {
    /// 定长 ASCII 连字符编码输出缓冲区。
    bytes: [u8; HYPHENATED_LEN],
}

impl fmt::Debug for UuidBuffer {
    /// 仅输出类型名称，避免打印未格式化或残留的栈字节数组。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UuidBuffer").finish_non_exhaustive()
    }
}

impl UuidBuffer {
    /// 创建一个新的 36 字节 UUID 格式化栈缓冲区。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_codec::uuid::{self, UuidBuffer};
    ///
    /// let parsed = uuid::string_to_uuid("550e8400-e29b-41d4-a716-446655440000").unwrap();
    /// let mut buffer = UuidBuffer::new();
    /// assert_eq!(uuid::uuid_to_str(&parsed, &mut buffer), "550e8400-e29b-41d4-a716-446655440000");
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self {
            bytes: [0; HYPHENATED_LEN],
        }
    }
}

impl Default for UuidBuffer {
    /// 创建一个等价于 [`UuidBuffer::new`] 的默认缓冲区。
    fn default() -> Self {
        Self::new()
    }
}

/// 将 UUID 编码为标准小写连字符文本，返回借用调用方缓冲区的字符串切片且零堆分配。
///
/// 返回值在 `buffer` 下一次可变使用前有效；需要独立拥有结果时请使用 [`uuid_to_string`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::uuid::{self, UuidBuffer};
///
/// let parsed = uuid::string_to_uuid("00000000-0000-0000-0000-000000000000").unwrap();
/// let mut buffer = UuidBuffer::default();
/// assert_eq!(uuid::uuid_to_str(&parsed, &mut buffer), "00000000-0000-0000-0000-000000000000");
/// ```
#[inline]
pub fn uuid_to_str<'a>(value: &Uuid, buffer: &'a mut UuidBuffer) -> &'a str {
    value.hyphenated().encode_lower(&mut buffer.bytes)
}

/// 使用局部 36 字节栈缓冲区将 UUID 小写连字符文本直接追加到已有字符串中。
///
/// 当 `output` 已有足够剩余容量时不触发堆分配。
///
/// # Examples
///
/// ```
/// use axutils_codec::uuid;
///
/// let parsed = uuid::string_to_uuid("00000000-0000-0000-0000-000000000000").unwrap();
/// let mut out = String::from("id=");
/// uuid::append_uuid(&mut out, &parsed);
/// assert_eq!(out, "id=00000000-0000-0000-0000-000000000000");
/// ```
#[inline]
pub fn append_uuid(output: &mut String, value: &Uuid) {
    let mut buffer = UuidBuffer::new();
    output.push_str(uuid_to_str(value, &mut buffer));
}

/// 将 UUID 编码为独立拥有的 36 字符标准小写连字符 `String`（单次精确预分配）。
///
/// # Examples
///
/// ```
/// use axutils_codec::uuid;
///
/// let parsed = uuid::string_to_uuid("550E8400-E29B-41D4-A716-446655440000").unwrap();
/// assert_eq!(uuid::uuid_to_string(&parsed), "550e8400-e29b-41d4-a716-446655440000");
/// ```
#[must_use]
pub fn uuid_to_string(value: &Uuid) -> String {
    let mut out = String::with_capacity(HYPHENATED_LEN);
    append_uuid(&mut out, value);
    out
}

/// 使用 `Uuid::try_parse` 解析字符串为 UUID。
///
/// 不自动裁剪空白；支持标准 simple、连字符、URN 及 Microsoft GUID 形式。
///
/// # Errors
///
/// 输入为空、长度错误、分隔符非法或含非十六进制字符时返回原生 [`UuidError`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::uuid;
///
/// assert!(uuid::string_to_uuid("550e8400e29b41d4a716446655440000").is_ok());
/// assert!(uuid::string_to_uuid("not-a-uuid").is_err());
/// ```
pub fn string_to_uuid(input: &str) -> Result<Uuid, UuidError> {
    Uuid::try_parse(input)
}
