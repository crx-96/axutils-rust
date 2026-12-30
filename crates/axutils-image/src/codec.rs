//! 共享解码预算辅助函数与常规光栅格式（JPEG / PNG / GIF / BMP）完整解码器。

#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "gif",
    feature = "bmp",
    feature = "tiff",
    feature = "ico"
))]
use std::io;
#[cfg(any(feature = "jpeg", feature = "png", feature = "gif", feature = "bmp"))]
use std::io::{BufReader, Read, Seek};

#[cfg(any(feature = "png", feature = "gif"))]
use image::AnimationDecoder;
#[cfg(any(feature = "png", feature = "webp", feature = "gif"))]
use image::Frames;
#[cfg(feature = "gif")]
use image::codecs::gif::GifDecoder;
#[cfg(feature = "png")]
use image::codecs::png::PngDecoder;
#[cfg(any(
    feature = "png",
    feature = "webp",
    feature = "gif",
    feature = "bmp",
    feature = "ico"
))]
use image::{ImageDecoder, ImageError, Limits as ImageDecodeLimits, error::LimitErrorKind};
#[cfg(feature = "bmp")]
use image::{ImageFormat as ImageCrateFormat, ImageReader};
#[cfg(feature = "jpeg")]
use zune_core::{bytestream::ZByteIoError, options::DecoderOptions};
#[cfg(feature = "jpeg")]
use zune_jpeg::{JpegDecoder, errors::DecodeErrors};

#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "gif",
    feature = "bmp",
    feature = "tiff",
    feature = "ico"
))]
use crate::{
    error::ImageValidationError,
    types::{ImageFormat, ImageLimits},
};

/// 构造 `image` 后端可识别的尺寸与分配预算，配合本包显式边界检查。
#[cfg(any(
    feature = "png",
    feature = "webp",
    feature = "gif",
    feature = "bmp",
    feature = "ico"
))]
pub(crate) fn decode_limits(limits: &ImageLimits) -> ImageDecodeLimits {
    let mut img_limits = ImageDecodeLimits::default();
    img_limits.max_image_width = Some(limits.max_side());
    img_limits.max_image_height = Some(limits.max_side());
    // image 的 max_alloc 仅作尽力限制，仍需在输出缓冲分配前显式校验。
    img_limits.max_alloc = Some(limits.max_alloc_bytes());
    img_limits
}

/// 拒绝零尺寸或超过单边/单图像素上限的图片，返回像素数供多帧累计预算复用。
#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "gif",
    feature = "bmp",
    feature = "tiff",
    feature = "ico"
))]
pub(crate) fn check_dimensions(
    (width, height): (u32, u32),
    limits: &ImageLimits,
) -> Result<u64, ImageValidationError> {
    let pixels = u64::from(width) * u64::from(height);
    if width == 0
        || height == 0
        || width > limits.max_side()
        || height > limits.max_side()
        || pixels > limits.max_pixels()
    {
        return Err(ImageValidationError::DimensionLimitExceeded {
            width,
            height,
            max_side: limits.max_side(),
            max_pixels: limits.max_pixels(),
        });
    }
    Ok(pixels)
}

/// 在静态图上限之上收紧动画画布像素上限，覆盖解码器并存多份合成帧的内存占用。
#[cfg(any(feature = "png", feature = "webp", feature = "gif"))]
pub(crate) fn check_animated_dimensions(
    dimensions: (u32, u32),
    limits: &ImageLimits,
) -> Result<(), ImageValidationError> {
    let pixels = check_dimensions(dimensions, limits)?;
    if pixels > limits.max_animated_pixels() {
        return Err(ImageValidationError::DimensionLimitExceeded {
            width: dimensions.0,
            height: dimensions.1,
            max_side: limits.max_side(),
            max_pixels: limits.max_animated_pixels(),
        });
    }
    Ok(())
}

/// 在字节预算内通过 `try_reserve_exact` 可失败分配解码缓冲，防止异常输入触发 OOM abort。
#[cfg(any(
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "bmp",
    feature = "tiff",
    feature = "ico"
))]
pub(crate) fn image_buffer(
    length: u64,
    limits: &ImageLimits,
) -> Result<Vec<u8>, ImageValidationError> {
    if length > limits.max_alloc_bytes() {
        return Err(ImageValidationError::AllocLimitExceeded {
            required: Some(length),
            limit: limits.max_alloc_bytes(),
        });
    }
    let alloc_len =
        usize::try_from(length).map_err(|_| ImageValidationError::AllocLimitExceeded {
            required: Some(length),
            limit: limits.max_alloc_bytes(),
        })?;
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(alloc_len)
        .map_err(|_| ImageValidationError::OutOfMemory)?;
    buffer.resize(alloc_len, 0);
    Ok(buffer)
}

/// 在创建输出缓冲前先核验尺寸与字节预算，再执行完整像素解码。
#[cfg(any(feature = "png", feature = "webp", feature = "bmp", feature = "ico"))]
pub(crate) fn decode_image(
    mut decoder: impl ImageDecoder,
    format: ImageFormat,
    limits: &ImageLimits,
) -> Result<(u32, u32), ImageValidationError> {
    let dimensions = decoder.dimensions();
    check_dimensions(dimensions, limits)?;
    let mut img_limits = decode_limits(limits);
    let total_bytes = decoder.total_bytes();
    let mut buffer = image_buffer(total_bytes, limits)?;
    img_limits
        .reserve(total_bytes)
        .map_err(|error| map_image_error(format, error, limits))?;
    decoder
        .set_limits(img_limits)
        .map_err(|error| map_image_error(format, error, limits))?;
    decoder
        .read_image(&mut buffer)
        .map_err(|error| map_image_error(format, error, limits))?;
    Ok(dimensions)
}

/// 逐帧解码并即时释放，限制总帧数与累计像素，拒绝空动画和任一损坏帧。
#[cfg(any(feature = "png", feature = "webp", feature = "gif"))]
pub(crate) fn validate_frames(
    frames: Frames<'_>,
    format: ImageFormat,
    limits: &ImageLimits,
) -> Result<(), ImageValidationError> {
    let mut count = 0_usize;
    let mut pixels = 0_u64;
    for frame in frames {
        count += 1;
        if count > limits.max_frames() {
            return Err(ImageValidationError::FrameLimitExceeded {
                max_frames: limits.max_frames(),
            });
        }
        let frame = frame.map_err(|error| map_image_error(format, error, limits))?;
        let frame_pixels = check_dimensions(frame.buffer().dimensions(), limits)?;
        pixels = pixels.checked_add(frame_pixels).ok_or(
            ImageValidationError::TotalPixelLimitExceeded {
                max_total_pixels: limits.max_total_pixels(),
            },
        )?;
        if pixels > limits.max_total_pixels() {
            return Err(ImageValidationError::TotalPixelLimitExceeded {
                max_total_pixels: limits.max_total_pixels(),
            });
        }
    }
    if count == 0 {
        return Err(ImageValidationError::InvalidContainer {
            format,
            reason: "empty_animation",
        });
    }
    Ok(())
}

/// 将 `image` 后端错误脱敏并正确区分截断 EOF、限额触发与真实磁盘 I/O 故障。
#[cfg(any(
    feature = "png",
    feature = "webp",
    feature = "gif",
    feature = "bmp",
    feature = "ico"
))]
pub(crate) fn map_image_error(
    format: ImageFormat,
    error: ImageError,
    limits: &ImageLimits,
) -> ImageValidationError {
    match error {
        ImageError::IoError(io_error) => {
            if io_error.kind() == io::ErrorKind::UnexpectedEof {
                ImageValidationError::DecodeFailed { format }
            } else {
                ImageValidationError::io("decode_read", io_error.kind())
            }
        }
        ImageError::Limits(limit_error) => match limit_error.kind() {
            LimitErrorKind::InsufficientMemory => ImageValidationError::AllocLimitExceeded {
                required: None,
                limit: limits.max_alloc_bytes(),
            },
            LimitErrorKind::DimensionError => ImageValidationError::InvalidContainer {
                format,
                reason: "decoder_dimension_limit",
            },
            _ => ImageValidationError::DecodeFailed { format },
        },
        _ => ImageValidationError::DecodeFailed { format },
    }
}

/// 将底层读错误按 `UnexpectedEof` 拆分为客户端容器不完整与服务端磁盘 I/O 故障。
#[cfg(any(feature = "webp", feature = "tiff", feature = "ico"))]
pub(crate) fn map_read_io_error(
    format: ImageFormat,
    operation: &'static str,
    reason: &'static str,
    error: io::Error,
) -> ImageValidationError {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        ImageValidationError::InvalidContainer { format, reason }
    } else {
        ImageValidationError::io(operation, error.kind())
    }
}

/// 使用 `zune-jpeg` 严格模式与扫描次数上限校验 JPEG 头与全部像素。
#[cfg(feature = "jpeg")]
pub(crate) fn validate_jpeg<R: Read + Seek>(
    reader: BufReader<R>,
    limits: &ImageLimits,
) -> Result<(u32, u32), ImageValidationError> {
    // image 的 JPEG facade 固定启用宽松模式；直接调用 zune-jpeg 严格模式拒绝损坏码流。
    let options = DecoderOptions::default()
        .set_strict_mode(true)
        .set_max_width(limits.max_side() as usize)
        .set_max_height(limits.max_side() as usize)
        .jpeg_set_max_scans(limits.max_jpeg_scans());
    let mut decoder = JpegDecoder::new_with_options(reader, options);
    decoder.decode_headers().map_err(map_jpeg_error)?;
    let info = decoder.info().ok_or(ImageValidationError::DecodeFailed {
        format: ImageFormat::Jpeg,
    })?;
    let dimensions = (u32::from(info.width), u32::from(info.height));
    check_dimensions(dimensions, limits)?;
    let length = decoder
        .output_buffer_size()
        .ok_or(ImageValidationError::DecodeFailed {
            format: ImageFormat::Jpeg,
        })?;
    let mut buffer = image_buffer(length as u64, limits)?;
    decoder.decode_into(&mut buffer).map_err(map_jpeg_error)?;
    Ok(dimensions)
}

/// 将 `zune-jpeg` 解码错误脱敏并保留非 EOF 的底层 I/O 服务端故障分类。
#[cfg(feature = "jpeg")]
fn map_jpeg_error(error: DecodeErrors) -> ImageValidationError {
    match error {
        DecodeErrors::IoErrors(ZByteIoError::StdIoError(io_error))
            if io_error.kind() != io::ErrorKind::UnexpectedEof =>
        {
            ImageValidationError::io("jpeg_read", io_error.kind())
        }
        _ => ImageValidationError::DecodeFailed {
            format: ImageFormat::Jpeg,
        },
    }
}

/// 校验 PNG 默认图；若为 APNG 则额外从头逐帧解码，覆盖不属于动画序列的默认图像。
#[cfg(feature = "png")]
pub(crate) fn validate_png<R: Read + Seek>(
    mut reader: BufReader<R>,
    limits: &ImageLimits,
) -> Result<(u32, u32), ImageValidationError> {
    let decoder = PngDecoder::with_limits(&mut reader, decode_limits(limits))
        .map_err(|error| map_image_error(ImageFormat::Png, error, limits))?;
    let animated = decoder
        .is_apng()
        .map_err(|error| map_image_error(ImageFormat::Png, error, limits))?;
    let dimensions = decoder.dimensions();
    if animated {
        check_animated_dimensions(dimensions, limits)?;
    }
    // APNG 默认图可以不参与动画播放，必须单独完整解码以覆盖两份像素数据。
    decode_image(decoder, ImageFormat::Png, limits)?;
    if animated {
        reader
            .rewind()
            .map_err(|error| ImageValidationError::io("rewind_apng", error.kind()))?;
        let decoder = PngDecoder::with_limits(reader, decode_limits(limits))
            .map_err(|error| map_image_error(ImageFormat::Png, error, limits))?;
        let apng = decoder
            .apng()
            .map_err(|error| map_image_error(ImageFormat::Png, error, limits))?;
        validate_frames(apng.into_frames(), ImageFormat::Png, limits)?;
    }
    Ok(dimensions)
}

/// 校验 GIF 画布及全部帧。
#[cfg(feature = "gif")]
pub(crate) fn validate_gif<R: Read + Seek>(
    reader: BufReader<R>,
    limits: &ImageLimits,
) -> Result<(u32, u32), ImageValidationError> {
    let mut decoder = GifDecoder::new(reader)
        .map_err(|error| map_image_error(ImageFormat::Gif, error, limits))?;
    let dimensions = decoder.dimensions();
    check_animated_dimensions(dimensions, limits)?;
    decoder
        .set_limits(decode_limits(limits))
        .map_err(|error| map_image_error(ImageFormat::Gif, error, limits))?;
    validate_frames(decoder.into_frames(), ImageFormat::Gif, limits)?;
    Ok(dimensions)
}

/// 校验 BMP 头与完整像素。
#[cfg(feature = "bmp")]
pub(crate) fn validate_bmp<R: Read + Seek>(
    reader: BufReader<R>,
    limits: &ImageLimits,
) -> Result<(u32, u32), ImageValidationError> {
    let mut image_reader = ImageReader::with_format(reader, ImageCrateFormat::Bmp);
    image_reader.limits(decode_limits(limits));
    let decoder = image_reader
        .into_decoder()
        .map_err(|error| map_image_error(ImageFormat::Bmp, error, limits))?;
    decode_image(decoder, ImageFormat::Bmp, limits)
}
