//! `axutils-text`：人类文本处理、格式校验、模板渲染与非密码学随机采样子包。
//!
//! 默认特性下零外部第三方依赖（仅依赖 `axutils-core`），直接提供：
//!
//! - [`mod@format`]：字节整段切片快路径 HTML 转义与非递归字面标记替换；
//! - [`mask`]：UTF-8 安全字符区间脱敏与邮箱脱敏（含首尾保留脱敏 [`mask_email_with_parts`]）；
//! - [`duration`]：中文持续时间格式化；
//! - [`validate`]：零依赖邮箱、大陆手机号、严格连字符 UUID 与 NUL/空白校验（彻底移除 `regex`）。
//!
//! 可选正交 feature：
//!
//! - `phone`：基于 `phonenumber` 与 32 字节栈缓冲的严格 E.164 国际手机号校验；
//! - `template-strfmt`：基于自定义 `FlatMapSerializer` 混合快路径的 `strfmt` 模板渲染；
//! - `template-minijinja`：基于只读严格环境的 MiniJinja 模板渲染；
//! - `rand`：非密码学随机字符串与数值区间采样。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

pub mod duration;
pub mod error;
pub mod format;
pub mod mask;
pub mod validate;

#[cfg(feature = "rand")]
#[cfg_attr(docsrs, doc(cfg(feature = "rand")))]
pub mod random;

#[cfg(any(feature = "template-strfmt", feature = "template-minijinja"))]
#[cfg_attr(
    docsrs,
    doc(cfg(any(feature = "template-strfmt", feature = "template-minijinja")))
)]
pub mod template;

pub use error::TextError;
pub use mask::mask_email_with_parts;
pub use validate::{has_nul, is_nonblank_no_nul, is_uuid_hyphenated};

#[cfg(any(feature = "template-strfmt", feature = "template-minijinja"))]
#[cfg_attr(
    docsrs,
    doc(cfg(any(feature = "template-strfmt", feature = "template-minijinja")))
)]
pub use template::{TemplateEngine, TemplateError};
