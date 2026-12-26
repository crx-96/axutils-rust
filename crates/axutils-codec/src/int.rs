//! 基于 `itoa` 的整数栈缓冲格式化与标准解析（启用 `int` feature 后可用）。
//!
//! 覆盖 Rust 全部 12 种有符号与无符号内建整数类型（`i8`..=`i128`、`isize`、`u8`..=`u128`、`usize`）。

use std::{fmt, num::ParseIntError, str::FromStr};

use itoa::Buffer as ItoaBuffer;

/// Sealed 约束模块，防止外部类型伪装为受支持的内建整数。
mod sealed {
    /// 仅在本模块内实现的标记 trait。
    pub trait IntegerSealed {}
}

/// 调用方持有的整数格式化栈缓冲区。
///
/// 不拥有堆资源；[`integer_to_str`] 返回的切片借用此缓冲区，在下一次可变使用前有效。
/// `Debug` 实现仅打印类型名，不暴露未初始化或残留的栈字节。
pub struct IntegerBuffer {
    /// `itoa` 底层定长栈缓冲区。
    inner: ItoaBuffer,
}

impl fmt::Debug for IntegerBuffer {
    /// 仅输出类型名称，避免暴露内部栈缓冲字节。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IntegerBuffer").finish_non_exhaustive()
    }
}

impl IntegerBuffer {
    /// 创建一个新的整数格式化栈缓冲区。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_codec::int::{self, IntegerBuffer};
    ///
    /// let mut buffer = IntegerBuffer::new();
    /// assert_eq!(int::integer_to_str(-7_i64, &mut buffer), "-7");
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: ItoaBuffer::new(),
        }
    }
}

impl Default for IntegerBuffer {
    /// 创建一个等价于 [`IntegerBuffer::new`] 的默认缓冲区。
    fn default() -> Self {
        Self::new()
    }
}

/// 受限的 12 种内建整数格式化分派 trait。
///
/// Sealed 约束确保仅内建整数实现此 trait；常规调用方请优先使用 [`integer_to_str`]。
#[allow(private_bounds)]
pub trait IntegerValue: sealed::IntegerSealed + FromStr<Err = ParseIntError> {
    /// 将整数写入调用方提供的栈缓冲区，并返回借用该缓冲区的十进制字符串切片。
    fn format_into(value: Self, buffer: &mut IntegerBuffer) -> &str;
}

macro_rules! impl_integer_value {
    ($($type:ty),+ $(,)?) => {
        $(
            impl sealed::IntegerSealed for $type {}

            impl IntegerValue for $type {
                #[inline]
                fn format_into(value: Self, buffer: &mut IntegerBuffer) -> &str {
                    buffer.inner.format(value)
                }
            }
        )+
    };
}

impl_integer_value!(
    i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize
);

/// 将整数格式化到调用方持有的栈缓冲区，返回借用切片且零堆分配。
///
/// 返回值在 `buffer` 下一次可变使用前有效；需要独立拥有结果时请使用 [`integer_to_string`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::int::{self, IntegerBuffer};
///
/// let mut buffer = IntegerBuffer::new();
/// assert_eq!(
///     int::integer_to_str(i128::MIN, &mut buffer),
///     "-170141183460469231731687303715884105728"
/// );
/// ```
#[inline]
pub fn integer_to_str<I>(value: I, buffer: &mut IntegerBuffer) -> &str
where
    I: IntegerValue,
{
    I::format_into(value, buffer)
}

/// 使用局部栈缓冲区将整数直接追加到已有字符串中，不创建中间 `String`。
///
/// 当 `output` 已有足够剩余容量时不触发堆分配。
///
/// # Examples
///
/// ```
/// use axutils_codec::int;
///
/// let mut out = String::from("id=");
/// int::append_integer(&mut out, 42_u64);
/// assert_eq!(out, "id=42");
/// ```
#[inline]
pub fn append_integer<I>(output: &mut String, value: I)
where
    I: IntegerValue,
{
    let mut buffer = IntegerBuffer::new();
    output.push_str(integer_to_str(value, &mut buffer));
}

/// 将整数格式化为独立拥有的 `String`。
///
/// 通过局部栈缓冲区取得精确十进制切片后单次 `.to_owned()` 分配，避免按固定最大长度浪费内存。
///
/// # Examples
///
/// ```
/// use axutils_codec::int;
///
/// assert_eq!(int::integer_to_string(-900_i32), "-900");
/// ```
#[must_use]
pub fn integer_to_string<I>(value: I) -> String
where
    I: IntegerValue,
{
    let mut buffer = IntegerBuffer::new();
    integer_to_str(value, &mut buffer).to_owned()
}

/// 使用标准库 `FromStr` 语义将十进制字符串解析为目标整数类型。
///
/// 不自动裁剪空白、不提供默认值，也不重写原生 [`ParseIntError`]。
///
/// # Errors
///
/// 输入为空、含空白或非法字符、符号不匹配或溢出时返回目标类型的 [`ParseIntError`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::int;
///
/// assert_eq!(int::string_to_integer::<i32>("-42").unwrap(), -42);
/// assert!(int::string_to_integer::<u8>("256").is_err());
/// ```
pub fn string_to_integer<T>(input: &str) -> Result<T, ParseIntError>
where
    T: IntegerValue,
{
    input.parse()
}
