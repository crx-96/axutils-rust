//! `axutils-crypto`：纯密码学与安全随机子包。
//!
//! 本包默认零外部第三方依赖（仅依赖工作区内部的 `axutils-core` 与零第三方依赖的
//! `axutils-codec`），所有密码学与观测能力均按正交 feature 显式启用：
//!
//! - `aes`：6 变体构造期预展开轮密钥的 [`AesCipher`]（AES-128/192/256 × GCM / CBC-PKCS7），
//!   与 3.x 二进制密文容器格式（`nonce || ciphertext || tag` / `iv || ciphertext`）100% 兼容，
//!   析构时自动清零展开后的轮密钥与 GHASH 表；
//! - `base64`：启用 `axutils-codec/base64`（不反向拉入 `aes`）；当与 `aes` 同时启用时，
//!   [`AesCipher`] 额外提供 `encrypt_base64` 与 `decrypt_base64`；
//! - `md5`：遗留系统兼容用 MD5 摘要（[`md5_bytes`]、[`md5_hex`]、[`md5_text`]、[`md5_hex_text`]）；
//! - `secure-random`：基于操作系统熵源与栈零化缓冲的 CSPRNG（[`secure_random_bytes`]、
//!   [`secure_random_digits`]、[`secure_random_hex`]）；
//! - `global`：与 `aes` 组合启用时，提供基于 [`axutils_core::cell::GlobalCell`] 的
//!   [`global_aes`] 进程级共享槽，支持显式卸载归零与测试作用域隔离；
//! - `tracing`：通过 [`axutils_core::telemetry`] 发射全链路脱敏的操作结果事件与惰性计时。
//!
//! 本包全部错误统一收口为 [`CryptoError`]（全局槽生命周期状态由
//! [`axutils_core::cell::GlobalError`] 独立承载），`Display`、`Debug` 与 `source()` 全链路脱敏，
//! 绝不回显明文、密文、密钥、IV 或原始随机字节。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

#[cfg(feature = "aes")]
extern crate aes as aes_backend;
#[cfg(feature = "md5")]
extern crate md5 as md5_backend;

pub mod error;

#[cfg(feature = "aes")]
#[cfg_attr(docsrs, doc(cfg(feature = "aes")))]
pub mod aes;

#[cfg(feature = "md5")]
#[cfg_attr(docsrs, doc(cfg(feature = "md5")))]
pub mod md5;

#[cfg(feature = "secure-random")]
#[cfg_attr(docsrs, doc(cfg(feature = "secure-random")))]
pub mod random;

pub use axutils_codec::TextEncoding;
#[cfg(feature = "base64")]
#[cfg_attr(docsrs, doc(cfg(feature = "base64")))]
pub use axutils_codec::base64::{Base64Alphabet, Base64Options};
pub use error::CryptoError;

#[cfg(feature = "aes")]
#[cfg_attr(docsrs, doc(cfg(feature = "aes")))]
pub use aes::{AesCipher, AesKey, AesKeyBits, AesMode};

#[cfg(all(feature = "aes", feature = "global"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "aes", feature = "global"))))]
pub use aes::global_aes;

#[cfg(feature = "md5")]
#[cfg_attr(docsrs, doc(cfg(feature = "md5")))]
pub use md5::{md5_bytes, md5_hex, md5_hex_text, md5_text};

#[cfg(feature = "secure-random")]
#[cfg_attr(docsrs, doc(cfg(feature = "secure-random")))]
pub use random::{secure_random_bytes, secure_random_digits, secure_random_hex};
