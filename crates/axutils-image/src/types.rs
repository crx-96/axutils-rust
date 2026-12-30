//! 图片格式、防炸弹预算限制与校验结果类型定义。

use crate::error::ImageValidationError;

/// 默认单边最大像素数（4096 px）。
const DEFAULT_MAX_SIDE: u32 = 4096;
/// 默认单张静态图最大像素数（16 MiP）。
const DEFAULT_MAX_PIXELS: u64 = 16 * 1024 * 1024;
/// 默认动画画布最大像素数（4 MiP），用于限制动画合成时的多份缓冲区占用。
const DEFAULT_MAX_ANIMATED_PIXELS: u64 = 4 * 1024 * 1024;
/// 默认单文件内所有帧、页或子图累计允许解码的最大像素数（64 MiP）。
const DEFAULT_MAX_TOTAL_PIXELS: u64 = 64 * 1024 * 1024;
/// 默认单文件允许的最大动画帧数、TIFF 页数或 ICO 子图数量。
const DEFAULT_MAX_FRAMES: usize = 120;
/// 默认单次受控解码缓冲区的最大字节数（64 MiB）。
const DEFAULT_MAX_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
/// 默认单个元数据标签在后端展开后的最大字节数（1 MiB）。
const DEFAULT_MAX_METADATA_BYTES: u64 = 1024 * 1024;
/// 默认渐进式 JPEG 允许的最大扫描次数。
const DEFAULT_MAX_JPEG_SCANS: usize = 100;

/// 支持校验的图片格式集合。
///
/// 枚举标注 `#[non_exhaustive]`，后续次版本可扩展新格式而不破坏调用方匹配。
/// 每种格式受同名 Cargo feature 控制；未启用对应特性时，校验将返回
/// [`ImageValidationError::FormatFeatureDisabled`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ImageFormat {
    /// JPEG 格式（受 `jpeg` feature 控制）。
    Jpeg,
    /// PNG / APNG 格式（受 `png` feature 控制）。
    Png,
    /// WebP 静态或动画格式（受 `webp` feature 控制）。
    Webp,
    /// GIF 静态或动画格式（受 `gif` feature 控制）。
    Gif,
    /// BMP 格式（受 `bmp` feature 控制）。
    Bmp,
    /// 经典单页或多页 TIFF 格式（受 `tiff` feature 控制）。
    Tiff,
    /// Windows ICO 图标容器格式（受 `ico` feature 控制）。
    Ico,
}

impl ImageFormat {
    /// 返回当前图片格式对应的标准 MIME 类型字符串。
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
            Self::Bmp => "image/bmp",
            Self::Tiff => "image/tiff",
            Self::Ico => "image/x-icon",
        }
    }

    /// 返回用于脱敏错误消息与日志的稳定小写格式名。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Gif => "gif",
            Self::Bmp => "bmp",
            Self::Tiff => "tiff",
            Self::Ico => "ico",
        }
    }

    /// 判断当前编译配置是否启用了该格式对应的解码特性。
    pub const fn is_enabled(self) -> bool {
        match self {
            Self::Jpeg => cfg!(feature = "jpeg"),
            Self::Png => cfg!(feature = "png"),
            Self::Webp => cfg!(feature = "webp"),
            Self::Gif => cfg!(feature = "gif"),
            Self::Bmp => cfg!(feature = "bmp"),
            Self::Tiff => cfg!(feature = "tiff"),
            Self::Ico => cfg!(feature = "ico"),
        }
    }

    /// 返回当前图片格式对应的常用小写文件扩展名（不含前导 `.`）。
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Gif => "gif",
            Self::Bmp => "bmp",
            Self::Tiff => "tif",
            Self::Ico => "ico",
        }
    }

    /// 根据文件扩展名（忽略 ASCII 大小写，允许可选前导 `.`）解析图片格式。
    ///
    /// 支持 `"jpg"`/`"jpeg"`、`"png"`、`"webp"`、`"gif"`、`"bmp"`、`"tif"`/`"tiff"`、`"ico"`；
    /// 未知或空扩展名返回 `None`。
    #[must_use]
    pub fn from_extension(ext: &str) -> Option<Self> {
        let trimmed = ext.strip_prefix('.').unwrap_or(ext);
        if trimmed.eq_ignore_ascii_case("jpg") || trimmed.eq_ignore_ascii_case("jpeg") {
            Some(Self::Jpeg)
        } else if trimmed.eq_ignore_ascii_case("png") {
            Some(Self::Png)
        } else if trimmed.eq_ignore_ascii_case("webp") {
            Some(Self::Webp)
        } else if trimmed.eq_ignore_ascii_case("gif") {
            Some(Self::Gif)
        } else if trimmed.eq_ignore_ascii_case("bmp") {
            Some(Self::Bmp)
        } else if trimmed.eq_ignore_ascii_case("tif") || trimmed.eq_ignore_ascii_case("tiff") {
            Some(Self::Tiff)
        } else if trimmed.eq_ignore_ascii_case("ico") {
            Some(Self::Ico)
        } else {
            None
        }
    }

    /// 返回当前编译配置下所有已启用对应解码 feature 的图片格式列表。
    #[must_use]
    pub fn enabled_formats() -> Vec<Self> {
        [
            Self::Jpeg,
            Self::Png,
            Self::Webp,
            Self::Gif,
            Self::Bmp,
            Self::Tiff,
            Self::Ico,
        ]
        .into_iter()
        .filter(|format| format.is_enabled())
        .collect()
    }
}

/// 图片防炸弹校验的资源与结构预算配置。
///
/// 所有字段均为私有，通过校验型 `with_*` 构建器调整，避免传入零值或平台不可表示的
/// 分配上限绕过安全边界。默认值面向常见 Web 媒体上传场景：
/// - `max_side`: `4096`
/// - `max_pixels`: `16_777_216`（16 MiP）
/// - `max_animated_pixels`: `4_194_304`（4 MiP）
/// - `max_total_pixels`: `67_108_864`（64 MiP）
/// - `max_frames`: `120`
/// - `max_alloc_bytes`: `67_108_864`（64 MiB）
/// - `max_metadata_bytes`: `1_048_576`（1 MiB）
/// - `max_jpeg_scans`: `100`
/// - `require_strict_trailer`: `true`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageLimits {
    max_side: u32,
    max_pixels: u64,
    max_animated_pixels: u64,
    max_total_pixels: u64,
    max_frames: usize,
    max_alloc_bytes: u64,
    max_metadata_bytes: u64,
    max_jpeg_scans: usize,
    require_strict_trailer: bool,
}

impl ImageLimits {
    /// 使用内置安全默认值创建 [`ImageLimits`]。
    pub const fn new() -> Self {
        Self {
            max_side: DEFAULT_MAX_SIDE,
            max_pixels: DEFAULT_MAX_PIXELS,
            max_animated_pixels: DEFAULT_MAX_ANIMATED_PIXELS,
            max_total_pixels: DEFAULT_MAX_TOTAL_PIXELS,
            max_frames: DEFAULT_MAX_FRAMES,
            max_alloc_bytes: DEFAULT_MAX_ALLOC_BYTES,
            max_metadata_bytes: DEFAULT_MAX_METADATA_BYTES,
            max_jpeg_scans: DEFAULT_MAX_JPEG_SCANS,
            require_strict_trailer: true,
        }
    }

    /// 设置单张图片或子图每条边允许的最大像素数；`0` 将返回 [`ImageValidationError::InvalidConfig`]。
    pub fn with_max_side(mut self, value: u32) -> Result<Self, ImageValidationError> {
        if value == 0 {
            return Err(ImageValidationError::InvalidConfig { field: "max_side" });
        }
        self.max_side = value;
        Ok(self)
    }

    /// 设置单张静态图允许的最大像素总数；`0` 将返回 [`ImageValidationError::InvalidConfig`]。
    pub fn with_max_pixels(mut self, value: u64) -> Result<Self, ImageValidationError> {
        if value == 0 {
            return Err(ImageValidationError::InvalidConfig {
                field: "max_pixels",
            });
        }
        self.max_pixels = value;
        Ok(self)
    }

    /// 设置动画画布允许的最大像素总数；`0` 将返回 [`ImageValidationError::InvalidConfig`]。
    pub fn with_max_animated_pixels(mut self, value: u64) -> Result<Self, ImageValidationError> {
        if value == 0 {
            return Err(ImageValidationError::InvalidConfig {
                field: "max_animated_pixels",
            });
        }
        self.max_animated_pixels = value;
        Ok(self)
    }

    /// 设置单个文件内所有帧、页或子图累计允许解码的最大像素总数；`0` 返回 [`ImageValidationError::InvalidConfig`]。
    pub fn with_max_total_pixels(mut self, value: u64) -> Result<Self, ImageValidationError> {
        if value == 0 {
            return Err(ImageValidationError::InvalidConfig {
                field: "max_total_pixels",
            });
        }
        self.max_total_pixels = value;
        Ok(self)
    }

    /// 设置允许的最大动画帧数、TIFF 页数或 ICO 子图数；`0` 返回 [`ImageValidationError::InvalidConfig`]。
    pub fn with_max_frames(mut self, value: usize) -> Result<Self, ImageValidationError> {
        if value == 0 {
            return Err(ImageValidationError::InvalidConfig {
                field: "max_frames",
            });
        }
        self.max_frames = value;
        Ok(self)
    }

    /// 设置单次受控解码缓冲区的最大字节数；`0` 或超出当前平台 `usize::MAX` 时返回 [`ImageValidationError::InvalidConfig`]。
    pub fn with_max_alloc_bytes(mut self, value: u64) -> Result<Self, ImageValidationError> {
        if value == 0 || usize::try_from(value).is_err() {
            return Err(ImageValidationError::InvalidConfig {
                field: "max_alloc_bytes",
            });
        }
        self.max_alloc_bytes = value;
        Ok(self)
    }

    /// 设置单个元数据标签在解码器内部展开后的最大字节数；`0` 或超出 `usize::MAX` 时返回 [`ImageValidationError::InvalidConfig`]。
    pub fn with_max_metadata_bytes(mut self, value: u64) -> Result<Self, ImageValidationError> {
        if value == 0 || usize::try_from(value).is_err() {
            return Err(ImageValidationError::InvalidConfig {
                field: "max_metadata_bytes",
            });
        }
        self.max_metadata_bytes = value;
        Ok(self)
    }

    /// 设置渐进式 JPEG 允许的最大扫描次数；`0` 返回 [`ImageValidationError::InvalidConfig`]。
    pub fn with_max_jpeg_scans(mut self, value: usize) -> Result<Self, ImageValidationError> {
        if value == 0 {
            return Err(ImageValidationError::InvalidConfig {
                field: "max_jpeg_scans",
            });
        }
        self.max_jpeg_scans = value;
        Ok(self)
    }

    /// 设置是否强制要求 PNG `IEND`、JPEG `EOI` 与 GIF `0x3B` 严格位于文件末尾。
    pub const fn with_require_strict_trailer(mut self, require: bool) -> Self {
        self.require_strict_trailer = require;
        self
    }

    /// 返回单边最大像素数。
    pub const fn max_side(&self) -> u32 {
        self.max_side
    }

    /// 返回单张静态图最大像素数。
    pub const fn max_pixels(&self) -> u64 {
        self.max_pixels
    }

    /// 返回动画画布最大像素数。
    pub const fn max_animated_pixels(&self) -> u64 {
        self.max_animated_pixels
    }

    /// 返回文件内多帧/多页/多子图累计最大像素数。
    pub const fn max_total_pixels(&self) -> u64 {
        self.max_total_pixels
    }

    /// 返回最大帧数、页数或子图数。
    pub const fn max_frames(&self) -> usize {
        self.max_frames
    }

    /// 返回单次受控解码缓冲区的最大字节数。
    pub const fn max_alloc_bytes(&self) -> u64 {
        self.max_alloc_bytes
    }

    /// 返回单个元数据标签展开后的最大字节数。
    pub const fn max_metadata_bytes(&self) -> u64 {
        self.max_metadata_bytes
    }

    /// 返回渐进式 JPEG 允许的最大扫描次数。
    pub const fn max_jpeg_scans(&self) -> usize {
        self.max_jpeg_scans
    }

    /// 返回是否启用严格尾标记检查。
    pub const fn require_strict_trailer(&self) -> bool {
        self.require_strict_trailer
    }
}

impl Default for ImageLimits {
    fn default() -> Self {
        Self::new()
    }
}

/// 完整内容校验通过后返回的图片元信息摘要。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidatedImageInfo {
    /// 由魔数识别并经完整解码确认的图片格式。
    pub format: ImageFormat,
    /// 与 [`Self::format`] 对应的标准 MIME 类型。
    pub mime_type: &'static str,
    /// 经完整解码确认的图片或画布宽度（单位：像素）；多子图 ICO 取面积最大项，多页 TIFF 取首页。
    pub width: u32,
    /// 经完整解码确认的图片或画布高度（单位：像素）；多子图 ICO 取面积最大项，多页 TIFF 取首页。
    pub height: u32,
}
