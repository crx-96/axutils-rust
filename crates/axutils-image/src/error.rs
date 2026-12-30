//! 图片内容校验的全链路脱敏错误模型。

use std::{error::Error, fmt, io};

use axutils_core::error::{ErrorCategory, ErrorMeta};

use crate::types::ImageFormat;

/// 图片内容校验与异步并发池操作的统一脱敏错误。
///
/// - 所有变体仅保存格式标签、数值限额、静态原因标识或标准 [`io::ErrorKind`]，
///   绝不保存文件路径、原始文件内容、底层第三方解码器错误文本或任务 panic 载荷；
/// - [`fmt::Display`]、[`fmt::Debug`] 与 [`Error::source`] 全链路脱敏，[`Error::source`] 恒返回 `None`；
/// - 调用方可通过 [`Self::is_client_error`] 明确区分“不可信客户端输入问题”（可映射为 4xx）与
///   “底层 I/O、内存分配、运行时缺失或调用方池/限额配置错误”（应映射为 5xx 或告警）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ImageValidationError {
    /// 输入长度为 0 字节，不包含任何图片数据。
    EmptyInput,
    /// 输入魔数不匹配任何已知受支持的图片格式。
    UnsupportedFormat,
    /// 识别到的图片格式不在调用方传入的 `allowed` 白名单中。
    FormatNotAllowed {
        /// 魔数识别出的实际图片格式。
        format: ImageFormat,
    },
    /// 识别到已知图片格式，但当前构建未启用对应的 Cargo feature。
    FormatFeatureDisabled {
        /// 未在编译期启用的图片格式。
        format: ImageFormat,
    },
    /// 文件过短、被截断，或 PNG/JPEG/GIF 末尾缺少合法结束标记（含存在尾随垃圾数据）。
    TruncatedOrInvalidTrailer {
        /// 受检图片格式。
        format: ImageFormat,
    },
    /// 图片或画布宽高为 0，或超过生效的边长/像素上限。
    DimensionLimitExceeded {
        /// 声明或解码出的宽度（像素）。
        width: u32,
        /// 声明或解码出的高度（像素）。
        height: u32,
        /// 生效的单边上限（像素）。
        max_side: u32,
        /// 生效的像素总数上限（静态图或动画画布上限）。
        max_pixels: u64,
    },
    /// 动画帧数、TIFF 页数或 ICO 子图数超过 `max_frames` 上限。
    FrameLimitExceeded {
        /// 生效的最大帧/页/子图上限。
        max_frames: usize,
    },
    /// 多帧、多页或 ICO 多子图累计解码像素超过 `max_total_pixels` 上限。
    TotalPixelLimitExceeded {
        /// 生效的累计解码像素上限。
        max_total_pixels: u64,
    },
    /// 单次解码缓冲、编码分块或元数据展开字节数超过预算上限。
    AllocLimitExceeded {
        /// 若可精确预估则为所需字节数；来自底层解码器限额错误时为 `None`。
        required: Option<u64>,
        /// 生效的字节预算上限。
        limit: u64,
    },
    /// 图片容器结构非法、越界、成环、存在重叠放大或内嵌尺寸不一致。
    InvalidContainer {
        /// 受检图片格式。
        format: ImageFormat,
        /// 稳定脱敏的静态失败原因标识（如 `"ifd_cycle"`、`"dimensions_mismatch"`）。
        reason: &'static str,
    },
    /// 底层解码器在头解析或像素解码阶段判定数据损坏、截断或超出扫描限制。
    DecodeFailed {
        /// 受检图片格式。
        format: ImageFormat,
    },
    /// 底层文件元数据、复制句柄、定位或读取发生非 EOF 的系统 I/O 失败。
    Io {
        /// 稳定脱敏的小写蛇形操作名（如 `"file_metadata"`、`"read_magic"`）。
        operation: &'static str,
        /// 标准库 I/O 错误分类。
        kind: io::ErrorKind,
    },
    /// 在预算范围内调用可失败内存分配（`try_reserve_exact`）仍遭遇宿主机内存不足。
    OutOfMemory,
    /// 调用方传入了非法的限额或并发池配置参数。
    InvalidConfig {
        /// 无效的配置字段名（如 `"max_side"`、`"max_concurrency"`）。
        field: &'static str,
    },
    /// 异步校验入口执行时当前线程未处于活跃的 Tokio runtime 上下文中。
    RuntimeRequired,
    /// 并发准入信号量已关闭或异步校验池不可用。
    PoolUnavailable,
    /// 阻塞解码工作任务异常取消或发生 panic。
    TaskJoin {
        /// 任务是否因取消或 runtime 关闭中止。
        cancelled: bool,
        /// 任务是否因 panic 异常终止。
        panic: bool,
    },
}

impl ImageValidationError {
    /// 判断错误是否源于不可信客户端输入（损坏、格式不支持/未启用、超限等）。
    ///
    /// - 返回 `true`：输入内容本身不合法或超出安全预算，业务层通常可映射为 4xx 客户端错误；
    /// - 返回 `false`：底层磁盘 I/O、宿主机内存不足、运行时缺失、任务异常或非法池/限额配置，
    ///   属于服务端或调用方编程故障，不应归咎于上传内容。
    pub const fn is_client_error(&self) -> bool {
        matches!(
            self,
            Self::EmptyInput
                | Self::UnsupportedFormat
                | Self::FormatNotAllowed { .. }
                | Self::FormatFeatureDisabled { .. }
                | Self::TruncatedOrInvalidTrailer { .. }
                | Self::DimensionLimitExceeded { .. }
                | Self::FrameLimitExceeded { .. }
                | Self::TotalPixelLimitExceeded { .. }
                | Self::AllocLimitExceeded { .. }
                | Self::InvalidContainer { .. }
                | Self::DecodeFailed { .. }
        )
    }

    /// 构造脱敏后的底层 I/O 错误。
    pub(crate) const fn io(operation: &'static str, kind: io::ErrorKind) -> Self {
        Self::Io { operation, kind }
    }
}

impl fmt::Display for ImageValidationError {
    /// 输出不含文件路径、原始字节或底层错误原文的稳定脱敏描述。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => formatter.write_str("image input is empty"),
            Self::UnsupportedFormat => formatter.write_str("unsupported image format"),
            Self::FormatNotAllowed { format } => {
                write!(
                    formatter,
                    "image format `{}` is not allowed",
                    format.as_str()
                )
            }
            Self::FormatFeatureDisabled { format } => write!(
                formatter,
                "image format `{}` support is disabled at compile time",
                format.as_str()
            ),
            Self::TruncatedOrInvalidTrailer { format } => write!(
                formatter,
                "image `{}` is truncated or missing a valid trailer",
                format.as_str()
            ),
            Self::DimensionLimitExceeded {
                width,
                height,
                max_side,
                max_pixels,
            } => write!(
                formatter,
                "image dimensions {width}x{height} exceed limits (max side {max_side}, max pixels {max_pixels})"
            ),
            Self::FrameLimitExceeded { max_frames } => {
                write!(formatter, "image exceeds the {max_frames}-frame limit")
            }
            Self::TotalPixelLimitExceeded { max_total_pixels } => write!(
                formatter,
                "image cumulative decoded pixels exceed the {max_total_pixels}-pixel limit"
            ),
            Self::AllocLimitExceeded {
                required: Some(required),
                limit,
            } => write!(
                formatter,
                "image decode buffer ({required} bytes) exceeds the {limit}-byte limit"
            ),
            Self::AllocLimitExceeded {
                required: None,
                limit,
            } => write!(
                formatter,
                "image decode allocation exceeds the {limit}-byte limit"
            ),
            Self::InvalidContainer { format, reason } => write!(
                formatter,
                "invalid `{}` image container: {reason}",
                format.as_str()
            ),
            Self::DecodeFailed { format } => {
                write!(
                    formatter,
                    "failed to decode `{}` image content",
                    format.as_str()
                )
            }
            Self::Io { operation, kind } => {
                write!(
                    formatter,
                    "image I/O operation `{operation}` failed: {kind}"
                )
            }
            Self::OutOfMemory => {
                formatter.write_str("insufficient host memory to allocate image decode buffer")
            }
            Self::InvalidConfig { field } => {
                write!(
                    formatter,
                    "invalid image validation configuration `{field}`"
                )
            }
            Self::RuntimeRequired => {
                formatter.write_str("a Tokio runtime is required for async image validation")
            }
            Self::PoolUnavailable => formatter.write_str("image validation pool is unavailable"),
            Self::TaskJoin {
                cancelled: true, ..
            } => formatter.write_str("blocking image validation task was cancelled"),
            Self::TaskJoin { panic: true, .. } => {
                formatter.write_str("blocking image validation task panicked")
            }
            Self::TaskJoin { .. } => {
                formatter.write_str("blocking image validation task terminated unexpectedly")
            }
        }
    }
}

impl Error for ImageValidationError {}

impl ErrorMeta for ImageValidationError {
    /// 将图片校验错误映射为统一的 [`ErrorCategory`]。
    fn category(&self) -> ErrorCategory {
        match self {
            Self::EmptyInput
            | Self::UnsupportedFormat
            | Self::FormatNotAllowed { .. }
            | Self::FormatFeatureDisabled { .. }
            | Self::DimensionLimitExceeded { .. }
            | Self::FrameLimitExceeded { .. }
            | Self::TotalPixelLimitExceeded { .. }
            | Self::AllocLimitExceeded { .. } => ErrorCategory::InvalidInput,
            Self::TruncatedOrInvalidTrailer { .. }
            | Self::InvalidContainer { .. }
            | Self::DecodeFailed { .. } => ErrorCategory::Codec,
            Self::Io { kind, .. } => classify_io_kind(*kind),
            Self::OutOfMemory | Self::PoolUnavailable => ErrorCategory::Unavailable,
            Self::InvalidConfig { .. } | Self::RuntimeRequired => ErrorCategory::Config,
            Self::TaskJoin { .. } => ErrorCategory::Internal,
        }
    }

    /// 返回面向可观测性与告警的稳定小写蛇形错误码。
    fn error_code(&self) -> &'static str {
        match self {
            Self::EmptyInput => "image_empty_input",
            Self::UnsupportedFormat => "image_unsupported_format",
            Self::FormatNotAllowed { .. } => "image_format_not_allowed",
            Self::FormatFeatureDisabled { .. } => "image_format_feature_disabled",
            Self::TruncatedOrInvalidTrailer { .. } => "image_invalid_trailer",
            Self::DimensionLimitExceeded { .. } => "image_dimension_limit_exceeded",
            Self::FrameLimitExceeded { .. } => "image_frame_limit_exceeded",
            Self::TotalPixelLimitExceeded { .. } => "image_total_pixel_limit_exceeded",
            Self::AllocLimitExceeded { .. } => "image_alloc_limit_exceeded",
            Self::InvalidContainer { .. } => "image_invalid_container",
            Self::DecodeFailed { .. } => "image_decode_failed",
            Self::Io { .. } => "image_io",
            Self::OutOfMemory => "image_out_of_memory",
            Self::InvalidConfig { .. } => "image_invalid_config",
            Self::RuntimeRequired => "image_runtime_required",
            Self::PoolUnavailable => "image_pool_unavailable",
            Self::TaskJoin { .. } => "image_task_join",
        }
    }

    /// 仅将瞬态资源短缺或瞬态系统 I/O 中断标记为可重试，客户端损坏/超限与配置错误均不可重试。
    fn is_retryable(&self) -> bool {
        match self {
            Self::Io { kind, .. } => matches!(
                kind,
                io::ErrorKind::Interrupted
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::WouldBlock
                    | io::ErrorKind::ResourceBusy
            ),
            Self::OutOfMemory | Self::PoolUnavailable => true,
            _ => false,
        }
    }
}

/// 将标准库 [`io::ErrorKind`] 归类为高层 [`ErrorCategory`]。
fn classify_io_kind(kind: io::ErrorKind) -> ErrorCategory {
    match kind {
        io::ErrorKind::PermissionDenied => ErrorCategory::Auth,
        io::ErrorKind::TimedOut => ErrorCategory::Timeout,
        io::ErrorKind::InvalidInput => ErrorCategory::InvalidInput,
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock | io::ErrorKind::ResourceBusy => {
            ErrorCategory::Unavailable
        }
        _ => ErrorCategory::Io,
    }
}
