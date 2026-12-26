//! 敏感凭据包装与恒脱敏格式化原语。
//!
//! - [`Redacted<T>`] 用于阻止任意值的 [`fmt::Debug`] 与 [`fmt::Display`] 泄露明文；
//! - [`Secret<T>`]、[`SecretString`] 与 [`SecretBytes`] 用于承载密钥、密码与令牌，
//!   全链路恒输出 [`REDACTED_PLACEHOLDER`]；启用 `zeroize` feature 后，[`SecretString`] 与
//!   [`SecretBytes`] 在析构时自动擦除堆内存，同时为 [`Secret<T>`] 提供 [`Zeroize`] 实现。

use std::fmt;

#[cfg(feature = "zeroize")]
pub use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// 脱敏输出统一使用的占位文本。
pub const REDACTED_PLACEHOLDER: &str = "[REDACTED]";

/// 恒脱敏展示包装器，防止敏感字段通过 [`fmt::Debug`] 或 [`fmt::Display`] 意外泄露。
///
/// 该类型不引入额外的内存擦除开销，适用于连接 URL、用户名、文件路径片段或业务标识等
/// 需要防日志泄露但不一定是密钥字节的值。
#[derive(Clone, Default, Eq, PartialEq, Hash)]
pub struct Redacted<T> {
    /// 被保护的内部值；仅允许通过显式方法访问。
    inner: T,
}

impl<T> Redacted<T> {
    /// 使用给定值构造脱敏包装器。
    pub const fn new(value: T) -> Self {
        Self { inner: value }
    }

    /// 显式借用内部明文值。
    pub const fn expose(&self) -> &T {
        &self.inner
    }

    /// 显式可变借用内部明文值。
    pub const fn expose_mut(&mut self) -> &mut T {
        &mut self.inner
    }

    /// 消费包装器并取回内部明文值。
    pub fn into_inner(self) -> T {
        self.inner
    }
}

impl<T> From<T> for Redacted<T> {
    /// 将原始值包装为 [`Redacted<T>`]。
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T> fmt::Debug for Redacted<T> {
    /// 恒输出脱敏占位符，绝不打印内部值。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED_PLACEHOLDER)
    }
}

impl<T> fmt::Display for Redacted<T> {
    /// 恒输出脱敏占位符，绝不打印内部值。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED_PLACEHOLDER)
    }
}

/// 敏感密钥或凭据的泛型脱敏容器。
///
/// 无论是否启用 `zeroize` feature，[`Secret<T>`] 的泛型签名始终保持一致（遵循 Cargo
/// feature 加法原则），且 [`fmt::Debug`] 与 [`fmt::Display`] 恒输出 [`REDACTED_PLACEHOLDER`]。
/// 启用 `zeroize` feature 后，对任意 `T: Zeroize` 自动实现 [`Zeroize`]。
#[derive(Clone, Default, Eq, PartialEq)]
pub struct Secret<T> {
    /// 被保护的敏感凭据。
    inner: T,
}

impl<T> Secret<T> {
    /// 使用给定敏感值构造 [`Secret<T>`]。
    pub const fn new(value: T) -> Self {
        Self { inner: value }
    }

    /// 显式只读访问内部敏感值。
    pub const fn expose(&self) -> &T {
        &self.inner
    }

    /// 显式可变访问内部敏感值。
    pub const fn expose_mut(&mut self) -> &mut T {
        &mut self.inner
    }

    /// 消费容器并移出内部值；调用方需自行负责后续生命周期安全。
    pub fn into_inner(self) -> T {
        self.inner
    }
}

impl<T> From<T> for Secret<T> {
    /// 将原始敏感值包装为 [`Secret<T>`]。
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T> fmt::Debug for Secret<T> {
    /// 恒输出脱敏占位符，绝不打印敏感值。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED_PLACEHOLDER)
    }
}

impl<T> fmt::Display for Secret<T> {
    /// 恒输出脱敏占位符，绝不打印敏感值。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED_PLACEHOLDER)
    }
}

#[cfg(feature = "zeroize")]
impl<T: Zeroize> Zeroize for Secret<T> {
    /// 显式擦除内部敏感值占用的内存。
    fn zeroize(&mut self) {
        self.inner.zeroize();
    }
}

/// 敏感字符串容器；启用 `zeroize` feature 时在析构阶段自动清零内存。
#[derive(Clone, Eq, PartialEq)]
pub struct SecretString {
    /// 启用 `zeroize` 时使用 [`Zeroizing<String>`] 保障析构清零；未启用时退化为普通 [`String`]。
    #[cfg(feature = "zeroize")]
    inner: Zeroizing<String>,
    /// 未启用 `zeroize` 时的内部字符串存储。
    #[cfg(not(feature = "zeroize"))]
    inner: String,
}

impl SecretString {
    /// 构造包含给定明文字符串的 [`SecretString`]。
    pub fn new(value: impl Into<String>) -> Self {
        #[cfg(feature = "zeroize")]
        {
            Self {
                inner: Zeroizing::new(value.into()),
            }
        }
        #[cfg(not(feature = "zeroize"))]
        {
            Self {
                inner: value.into(),
            }
        }
    }

    /// 显式借用内部明文字符串切片。
    pub fn expose(&self) -> &str {
        self.inner.as_str()
    }

    /// 返回明文字符串的字节长度。
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// 判断敏感字符串是否为空。
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

impl From<String> for SecretString {
    /// 从拥有型字符串构造 [`SecretString`]。
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for SecretString {
    /// 从借用字符串切片构造 [`SecretString`]。
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl fmt::Debug for SecretString {
    /// 恒输出脱敏占位符，绝不泄露明文或长度。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED_PLACEHOLDER)
    }
}

impl fmt::Display for SecretString {
    /// 恒输出脱敏占位符，绝不泄露明文或长度。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED_PLACEHOLDER)
    }
}

#[cfg(feature = "zeroize")]
impl Zeroize for SecretString {
    /// 立即擦除字符串缓冲区内容。
    fn zeroize(&mut self) {
        self.inner.zeroize();
    }
}

#[cfg(feature = "zeroize")]
impl ZeroizeOnDrop for SecretString {}

/// 敏感字节缓冲容器；启用 `zeroize` feature 时在析构阶段自动清零内存。
#[derive(Clone, Eq, PartialEq)]
pub struct SecretBytes {
    /// 启用 `zeroize` 时使用 [`Zeroizing<Vec<u8>>`] 保障析构清零。
    #[cfg(feature = "zeroize")]
    inner: Zeroizing<Vec<u8>>,
    /// 未启用 `zeroize` 时的内部字节缓冲存储。
    #[cfg(not(feature = "zeroize"))]
    inner: Vec<u8>,
}

impl SecretBytes {
    /// 构造包含给定敏感字节的 [`SecretBytes`]。
    pub fn new(value: impl Into<Vec<u8>>) -> Self {
        #[cfg(feature = "zeroize")]
        {
            Self {
                inner: Zeroizing::new(value.into()),
            }
        }
        #[cfg(not(feature = "zeroize"))]
        {
            Self {
                inner: value.into(),
            }
        }
    }

    /// 显式借用内部敏感字节切片。
    pub fn expose(&self) -> &[u8] {
        self.inner.as_slice()
    }

    /// 返回敏感字节长度。
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// 判断敏感字节序列是否为空。
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

impl From<Vec<u8>> for SecretBytes {
    /// 从拥有型字节缓冲构造 [`SecretBytes`]。
    fn from(value: Vec<u8>) -> Self {
        Self::new(value)
    }
}

impl From<&[u8]> for SecretBytes {
    /// 从借用字节切片构造 [`SecretBytes`]。
    fn from(value: &[u8]) -> Self {
        Self::new(value)
    }
}

impl fmt::Debug for SecretBytes {
    /// 恒输出脱敏占位符，绝不泄露字节内容或长度。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED_PLACEHOLDER)
    }
}

impl fmt::Display for SecretBytes {
    /// 恒输出脱敏占位符，绝不泄露字节内容或长度。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED_PLACEHOLDER)
    }
}

#[cfg(feature = "zeroize")]
impl Zeroize for SecretBytes {
    /// 立即擦除字节缓冲区内容。
    fn zeroize(&mut self) {
        self.inner.zeroize();
    }
}

#[cfg(feature = "zeroize")]
impl ZeroizeOnDrop for SecretBytes {}
