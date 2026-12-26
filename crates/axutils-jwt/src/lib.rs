//! `axutils-jwt`：固定算法、受限声明与脱敏错误边界的 JWS 签发与验签子包。
//!
//! 本包提供 12 种 JWS 签名算法（HS256/384/512、RS256/384/512、PS256/384/512、
//! ES256/384、Ed25519），不支持 JWE 载荷加密、`alg=none`、JWKS 或运行时密钥轮换。
//!
//! # 安全与性能设计
//!
//! - **先验签、后解码载荷**：[`JwtCodec::decode`] 先校验总令牌字节上限（64 KiB）、
//!   三段紧凑结构、Header 字节上限（1 KiB）与 Header 算法/字段白名单，随后立即执行
//!   密码学验签；仅在签名验证通过后，才对已认证载荷执行 Base64URL 解码与 JSON 反序列化，
//!   避免未认证输入触发解析开销或递归攻击。
//! - **单遍有界解码**：已认证载荷通过带容器深度、对象成员数、数组长度与重复键检测的
//!   单遍反序列化器同步完成结构校验、标准声明（`exp`/`nbf`/`iat`/`aud`/`iss`/`sub`）
//!   校验与业务载荷反序列化。
//! - **确定性时钟**：提供公开可注入的 [`Clock`] 特征（默认 [`SystemClock`]）以及
//!   [`JwtCodec::decode_at`] / [`JwtCodec::decode_with_clock`]，便于确定性边界测试。
//! - **全链路脱敏**：[`JwtError`] 实现 [`axutils_core::error::ErrorMeta`]，其
//!   `Display`、`Debug` 与 `source()` 均绝不泄露令牌、密钥、声明原文或第三方错误细节。
//! - **可选全局槽与观测**：启用 `global` feature 后可通过 [`global`] 访问基于
//!   [`axutils_core::cell::GlobalCell`] 的可替换、可作用域隔离全局编解码器；启用
//!   `tracing` feature 后接入惰性计时与脱敏观测事件。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

mod algorithm;
mod claims;
mod clock;
mod codec;
mod config;
mod error;
mod header;
mod key;

pub use algorithm::JwtAlgorithm;
pub use clock::{Clock, SystemClock};
pub use codec::JwtCodec;
pub use config::{JwtConfig, JwtValidation};
pub use error::JwtError;
pub use key::{JwtSigningKey, JwtVerificationKey};

#[cfg(feature = "global")]
#[cfg_attr(docsrs, doc(cfg(feature = "global")))]
pub use axutils_core::cell::{GlobalCell, GlobalError};

/// 返回进程级共享的全局 JWT 编解码器槽位。
///
/// 底层基于 [`GlobalCell`] 实现，支持一次性初始化（[`GlobalCell::init`]）、热替换
/// （[`GlobalCell::replace`]）、卸载清零（[`GlobalCell::take`]）以及测试友好的线程局部
/// 作用域覆盖（[`GlobalCell::with_scoped`]）。全局生命周期状态错误统一通过
/// [`GlobalError`] 报告，与业务错误 [`JwtError`] 完全隔离。
///
/// # Examples
///
/// ```
/// use axutils_jwt::{
///     JwtAlgorithm, JwtCodec, JwtSigningKey, JwtValidation, JwtVerificationKey, global,
/// };
///
/// let codec = JwtCodec::duplex(
///     JwtAlgorithm::Hs256,
///     JwtSigningKey::from_hmac_secret([0x11; 32]).unwrap(),
///     JwtVerificationKey::from_hmac_secret([0x11; 32]).unwrap(),
///     JwtValidation::new().with_require_exp(false),
/// )
/// .unwrap();
///
/// global().with_scoped(codec, || {
///     let active = global().get().unwrap();
///     let token = active.encode(&serde_json::json!({"sub": "alice"})).unwrap();
///     let claims: serde_json::Value = active.decode(&token).unwrap();
///     assert_eq!(claims["sub"], "alice");
/// });
/// ```
#[cfg(feature = "global")]
#[cfg_attr(docsrs, doc(cfg(feature = "global")))]
pub fn global() -> &'static GlobalCell<JwtCodec> {
    /// 进程级全局 JWT 编解码器槽实例。
    static GLOBAL_JWT_CODEC: GlobalCell<JwtCodec> = GlobalCell::new();
    &GLOBAL_JWT_CODEC
}
