//! `axutils-codec`：无密钥确定性数据表示与编解码子包。
//!
//! 默认特性下零外部第三方依赖（仅依赖 `axutils-core`），直接提供十六进制编解码（[`hex`]）
//! 与 UTF-8 文本编码（[`text::TextEncoding::Utf8`]）。其余能力按正交 feature 独立启用：
//!
//! - `int`：12 种 Rust 内建整数基于 `itoa` 的无堆分配栈缓冲格式化与解析（`int`）。
//! - `float`：`f32` / `f64` 基于单引擎 `zmij` 的栈缓冲格式化与解析（`float`）。
//! - `uuid`：UUID 标准小写连字符格式的栈缓冲编码与解析（`uuid`）。
//! - `base64`：RFC 4648 四变体严格 Base64 编解码及文本互通入口（`base64`）。
//! - `charset`：6 种 WHATWG 传统字符集编解码（[`text::TextEncoding`] 扩展变体）。
//! - `serde`：面向 DTO 的严格十进制 `i64` 字符串与 PATCH 存在性反序列化辅助（`serde`）。
//!
//! 本包废除了 3.x 中的 `*Utils` 空壳结构体，统一以按职责划分的自由函数模块对外提供能力，
//! 并使用脱敏的 [`CodecError`] 实现 [`axutils_core::error::ErrorMeta`]。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

pub mod error;
pub mod hex;
pub mod text;

#[cfg(feature = "base64")]
#[cfg_attr(docsrs, doc(cfg(feature = "base64")))]
pub mod base64;

#[cfg(feature = "float")]
#[cfg_attr(docsrs, doc(cfg(feature = "float")))]
pub mod float;

#[cfg(feature = "int")]
#[cfg_attr(docsrs, doc(cfg(feature = "int")))]
pub mod int;

#[cfg(feature = "serde")]
#[cfg_attr(docsrs, doc(cfg(feature = "serde")))]
pub mod serde;

#[cfg(feature = "uuid")]
#[cfg_attr(docsrs, doc(cfg(feature = "uuid")))]
pub mod uuid;

pub use error::CodecError;
pub use text::TextEncoding;
