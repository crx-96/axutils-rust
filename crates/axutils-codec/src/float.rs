//! 基于单引擎 `zmij` 的浮点数栈缓冲格式化与标准解析（启用 `float` feature 后可用）。
//!
//! 4.0 已合并旧版双引擎并移除 `ryu` 与 `FloatFormat` 枚举，统一保留性能与精确性兼优的 `zmij`
//! 作为唯一最短往返十进制浮点格式化后端。

use std::{fmt, num::ParseFloatError, str::FromStr};

use zmij::Buffer as ZmijBuffer;

/// Sealed 约束模块，防止外部类型伪装为受支持的浮点类型。
mod sealed {
    /// 仅在本模块内实现的标记 trait。
    pub trait FloatSealed {}
}

/// 调用方持有的浮点格式化栈缓冲区（单引擎 `zmij`）。
///
/// 不拥有堆资源；实现 [`Default`] 以简化复用。[`float_to_str`] 返回的切片借用此缓冲区，
/// 在下一次可变使用前有效；`Debug` 实现仅打印类型名，不暴露内部未初始化字节。
pub struct FloatBuffer {
    /// `zmij` 底层定长栈缓冲区。
    inner: ZmijBuffer,
}

impl fmt::Debug for FloatBuffer {
    /// 仅输出类型名称，不暴露内部栈缓冲字节。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FloatBuffer").finish_non_exhaustive()
    }
}

impl FloatBuffer {
    /// 创建一个新的 `zmij` 浮点格式化栈缓冲区。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_codec::float::{self, FloatBuffer};
    ///
    /// let mut buffer = FloatBuffer::new();
    /// assert_eq!(float::float_to_str(0.25_f32, &mut buffer), "0.25");
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: ZmijBuffer::new(),
        }
    }
}

impl Default for FloatBuffer {
    /// 创建一个等价于 [`FloatBuffer::new`] 的默认缓冲区。
    fn default() -> Self {
        Self::new()
    }
}

/// 受限的 `f32` / `f64` 浮点格式化分派 trait。
///
/// Sealed 约束确保仅内建 IEEE-754 浮点类型实现此 trait；常规调用方请优先使用 [`float_to_str`]。
#[allow(private_bounds)]
pub trait FloatValue: sealed::FloatSealed + FromStr<Err = ParseFloatError> {
    /// 将浮点数写入调用方提供的栈缓冲区，并返回借用该缓冲区的十进制字符串切片。
    fn format_into(value: Self, buffer: &mut FloatBuffer) -> &str;
}

macro_rules! impl_float_value {
    ($($type:ty),+ $(,)?) => {
        $(
            impl sealed::FloatSealed for $type {}

            impl FloatValue for $type {
                #[inline]
                fn format_into(value: Self, buffer: &mut FloatBuffer) -> &str {
                    buffer.inner.format(value)
                }
            }
        )+
    };
}

impl_float_value!(f32, f64);

/// 将 `f32` 或 `f64` 格式化到调用方持有的栈缓冲区，返回借用切片且零堆分配。
///
/// 返回值在 `buffer` 下一次可变使用前有效；特殊值（`NaN`、`inf`、`-inf`、`-0.0`）遵循
/// `zmij` 的标准输出格式。需要独立拥有结果时请使用 [`float_to_string`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::float::{self, FloatBuffer};
///
/// let mut buffer = FloatBuffer::default();
/// assert_eq!(float::float_to_str(-0.5_f64, &mut buffer), "-0.5");
/// ```
#[inline]
pub fn float_to_str<T>(value: T, buffer: &mut FloatBuffer) -> &str
where
    T: FloatValue,
{
    T::format_into(value, buffer)
}

/// 使用局部栈缓冲区将浮点数直接追加到已有字符串中，不创建中间 `String`。
///
/// 当 `output` 已有足够剩余容量时不触发堆分配。
///
/// # Examples
///
/// ```
/// use axutils_codec::float;
///
/// let mut out = String::from("value=");
/// float::append_float(&mut out, 1.25_f64);
/// assert_eq!(out, "value=1.25");
/// ```
#[inline]
pub fn append_float<T>(output: &mut String, value: T)
where
    T: FloatValue,
{
    let mut buffer = FloatBuffer::new();
    output.push_str(float_to_str(value, &mut buffer));
}

/// 将 `f32` 或 `f64` 格式化为独立拥有的 `String`。
///
/// 通过栈缓冲切片单次 `.to_owned()` 精确分配，消除旧版 `String::new()` 追加时的扩容开销。
///
/// # Examples
///
/// ```
/// use axutils_codec::float;
///
/// assert_eq!(float::float_to_string(1.5_f64), "1.5");
/// ```
#[must_use]
pub fn float_to_string<T>(value: T) -> String
where
    T: FloatValue,
{
    let mut buffer = FloatBuffer::new();
    float_to_str(value, &mut buffer).to_owned()
}

/// 使用标准库 `FromStr` 语义将字符串解析为 `f32` 或 `f64`。
///
/// 不自动裁剪空白、不提供默认值，也不重写原生 [`ParseFloatError`]。
///
/// # Errors
///
/// 输入为空、含空白或非法字符时返回目标类型的 [`ParseFloatError`]。
///
/// # Examples
///
/// ```
/// use axutils_codec::float;
///
/// assert_eq!(float::string_to_float::<f64>("-1.25e2").unwrap(), -125.0);
/// assert!(float::string_to_float::<f64>(" 1.0").is_err());
/// ```
pub fn string_to_float<T>(input: &str) -> Result<T, ParseFloatError>
where
    T: FloatValue,
{
    input.parse()
}
