//! `axutils-image`：有界防炸弹多格式图片严格内容校验子包。
//!
//! 本包属于 `axutils` 4.0 工作区 L3 领域层，面向文件上传与媒体入库等不可信输入场景，
//! 提供**纯流式预检 + 完整像素解码**的图片内容校验能力，绝不重编码或修改原始字节。
//!
//! # 核心安全保证
//!
//! - **零重编码与流式预检**：基于 `BufReader + Seek` 读取魔数、尾标记与容器头，避免一次性将大文件读入内存；
//! - **可失败有界分配**：所有像素与容器临时缓冲均受 [`ImageLimits`] 约束，并通过 `try_reserve_exact` 分配；
//! - **全格式深层加固**：覆盖 PNG/APNG 双路径解码、JPEG 严格模式与扫描上限、WebP RIFF/ANMF/ALPH
//!   容器预检、TIFF IFD 成环/标签展开/分块/内嵌 JPEG 预检与全页解码，以及 ICO 防重叠放大与子图一致性校验；
//! - **脱敏错误契约**：[`ImageValidationError`] 实现 [`axutils_core::error::ErrorMeta`]，
//!   全链路脱敏且 [`std::error::Error::source`] 恒为 `None`，清晰区分客户端输入问题与服务端资源/配置故障。
//!
//! # 正交 Feature 门控
//!
//! `default = []` 默认零第三方图片依赖，按需启用格式与异步池特性：
//! - 格式特性：`jpeg`、`png`、`webp`、`gif`、`bmp`、`tiff`、`ico`；
//! - 异步并发池：`async`（导出 `ImageValidationPool`，基于 `axutils-rt` 与 Tokio 信号量限流）。
//!
//! # 最小示例
//!
//! ```no_run
//! use std::fs::File;
//! use axutils_image::{ImageFormat, ImageLimits, validate_image_file};
//!
//! # fn demo() -> Result<(), Box<dyn std::error::Error>> {
//! let file = File::open("sample.png")?;
//! let limits = ImageLimits::default();
//! let info = validate_image_file(&file, &[ImageFormat::Png, ImageFormat::Jpeg], &limits)?;
//! assert_eq!(info.mime_type, info.format.mime_type());
//! # Ok(())
//! # }
//! ```

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "gif",
    feature = "bmp",
    feature = "tiff",
    feature = "ico"
))]
mod codec;
mod error;
#[cfg(feature = "ico")]
mod ico;
#[cfg(feature = "async")]
mod pool;
#[cfg(feature = "tiff")]
mod tiff;
mod types;
mod validator;
#[cfg(feature = "webp")]
mod webp;

pub use error::ImageValidationError;
#[cfg(feature = "async")]
#[cfg_attr(docsrs, doc(cfg(feature = "async")))]
pub use pool::ImageValidationPool;
pub use types::{ImageFormat, ImageLimits, ValidatedImageInfo};
pub use validator::{
    detect_image_format, detect_image_format_bytes, validate_image_bytes, validate_image_file,
    validate_image_reader,
};
