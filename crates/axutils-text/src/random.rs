//! 非密码学随机字符串与数值区间采样（启用 `rand` feature 后可用）。
//!
//! 本模块使用 `rand` 的线程本地 RNG，适用于测试数据、临时标识与一般业务取值；**严禁**用于
//! 密码、会话令牌、API 密钥或其他密码学敏感场景（请使用 `axutils-crypto`）。

use std::{collections::TryReserveError, ops::RangeInclusive};

use rand::distr::{Distribution, Uniform};

use crate::error::TextError;

/// ASCII 数字字符集。
const DIGITS: &[u8] = b"0123456789";

/// ASCII 小写字母字符集。
const LOWERCASE_LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyz";

/// ASCII 大写字母字符集。
const UPPERCASE_LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// ASCII 大小写混合字母字符集。
const MIXED_LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// ASCII 字母与数字字符集。
const ALPHANUMERIC: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// 字母随机字符串的大小写模式。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LetterCase {
    /// 仅生成小写 ASCII 字母 `a-z`。
    Lower,
    /// 仅生成大写 ASCII 字母 `A-Z`。
    Upper,
    /// 生成大小写混合 ASCII 字母 `a-zA-Z`。
    Mixed,
}

/// 生成指定长度的纯数字 ASCII 随机字符串（允许前导 `0`）。
///
/// # Errors
///
/// 结果容量超出平台可分配范围时返回 [`TryReserveError`]。
///
/// # Examples
///
/// ```
/// use axutils_text::random;
///
/// let value = random::numeric_string(12).unwrap();
/// assert_eq!(value.len(), 12);
/// assert!(value.bytes().all(|b| b.is_ascii_digit()));
/// ```
pub fn numeric_string(length: usize) -> Result<String, TryReserveError> {
    from_alphabet(length, DIGITS)
}

/// 按指定大小写模式生成纯字母 ASCII 随机字符串。
///
/// # Errors
///
/// 结果容量超出平台可分配范围时返回 [`TryReserveError`]。
///
/// # Examples
///
/// ```
/// use axutils_text::random::{self, LetterCase};
///
/// let value = random::alphabetic_string(12, LetterCase::Upper).unwrap();
/// assert_eq!(value.len(), 12);
/// assert!(value.bytes().all(|b| b.is_ascii_uppercase()));
/// ```
pub fn alphabetic_string(length: usize, case: LetterCase) -> Result<String, TryReserveError> {
    let alphabet = match case {
        LetterCase::Lower => LOWERCASE_LETTERS,
        LetterCase::Upper => UPPERCASE_LETTERS,
        LetterCase::Mixed => MIXED_LETTERS,
    };
    from_alphabet(length, alphabet)
}

/// 生成指定长度的数字字母 ASCII 随机字符串。
///
/// # Errors
///
/// 结果容量超出平台可分配范围时返回 [`TryReserveError`]。
///
/// # Examples
///
/// ```
/// use axutils_text::random;
///
/// let value = random::alphanumeric_string(16).unwrap();
/// assert_eq!(value.len(), 16);
/// assert!(value.bytes().all(|b| b.is_ascii_alphanumeric()));
/// ```
pub fn alphanumeric_string(length: usize) -> Result<String, TryReserveError> {
    from_alphabet(length, ALPHANUMERIC)
}

/// 从闭区间中均匀采样一个随机 `i64`。
///
/// # Errors
///
/// 区间反向或底层无法构造均匀分布时返回 [`TextError::InvalidRandomRange`]。
///
/// # Examples
///
/// ```
/// use axutils_text::random;
///
/// let value = random::integer(1..=100).unwrap();
/// assert!((1..=100).contains(&value));
/// assert_eq!(random::integer(42..=42), Ok(42));
/// ```
pub fn integer(range: RangeInclusive<i64>) -> Result<i64, TextError> {
    let distribution = Uniform::new_inclusive(*range.start(), *range.end())
        .map_err(|_| TextError::InvalidRandomRange)?;
    let mut rng = rand::rng();
    Ok(distribution.sample(&mut rng))
}

/// 从有限闭区间中均匀采样一个随机 `f64`。
///
/// # Errors
///
/// - 边界含 `NaN` 或无穷时返回 [`TextError::NonFiniteFloatRange`]；
/// - 区间反向或跨度不可表示时返回 [`TextError::InvalidRandomRange`]。
///
/// # Examples
///
/// ```
/// use axutils_text::random;
///
/// let value = random::float(-1.0..=1.0).unwrap();
/// assert!((-1.0..=1.0).contains(&value));
/// assert_eq!(random::float(2.5..=2.5), Ok(2.5));
/// ```
pub fn float(range: RangeInclusive<f64>) -> Result<f64, TextError> {
    let start = *range.start();
    let end = *range.end();
    if !start.is_finite() || !end.is_finite() {
        return Err(TextError::NonFiniteFloatRange);
    }

    let distribution =
        Uniform::new_inclusive(start, end).map_err(|_| TextError::InvalidRandomRange)?;
    let mut rng = rand::rng();
    Ok(distribution.sample(&mut rng))
}

/// 从非空 ASCII 字符集中均匀采样生成指定长度字符串；零长度直接返回空串以跳过 RNG 初始化。
fn from_alphabet(length: usize, alphabet: &[u8]) -> Result<String, TryReserveError> {
    if length == 0 {
        return Ok(String::new());
    }
    let mut value = String::new();
    value.try_reserve(length)?;

    let distribution =
        Uniform::new(0, alphabet.len()).expect("random string alphabet must not be empty");
    let mut rng = rand::rng();
    for _ in 0..length {
        value.push(alphabet[distribution.sample(&mut rng)] as char);
    }
    Ok(value)
}
