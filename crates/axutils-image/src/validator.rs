//! 多格式图片流式预检、魔数识别、尾标记检查与格式分发入口。

use std::{
    fs::File,
    io::{self, BufReader, Cursor, Read, Seek, SeekFrom},
};

#[cfg(any(feature = "jpeg", feature = "png", feature = "gif", feature = "bmp"))]
use crate::codec;
#[cfg(feature = "ico")]
use crate::ico;
#[cfg(feature = "tiff")]
use crate::tiff;
#[cfg(feature = "webp")]
use crate::webp;
use crate::{
    error::ImageValidationError,
    types::{ImageFormat, ImageLimits, ValidatedImageInfo},
};

/// PNG 文件头魔数。
pub(crate) const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
/// PNG 的完整 IEND 块，包含零数据长度和固定 CRC。
pub(crate) const PNG_END: [u8; 12] = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82];

/// 校验本地文件句柄中的图片内容，不修改也不重编码原始字节。
///
/// 通过 `File::try_clone` 复制句柄并重定位到文件起始处进行流式预检与完整像素解码；
/// 由于操作系统中克隆的 `File` 与原句柄共享文件偏移，调用返回后原句柄的文件游标位置未定义，
/// 若调用方继续读取原句柄应先自行 `rewind`。
///
/// # Errors
///
/// - 输入为空、魔数不受支持、格式不在 `allowed` 中、对应格式 feature 未启用、尾标记缺失、
///   容器损坏或超出 [`ImageLimits`] 预算时返回客户端错误（`err.is_client_error() == true`）；
/// - 底层文件元数据、复制句柄、定位、读取失败或宿主机内存分配不足时返回服务端错误
///   （`err.is_client_error() == false`）。
pub fn validate_image_file(
    file: &File,
    allowed: &[ImageFormat],
    limits: &ImageLimits,
) -> Result<ValidatedImageInfo, ImageValidationError> {
    let byte_size = file
        .metadata()
        .map_err(|error| ImageValidationError::io("file_metadata", error.kind()))?
        .len();
    let cloned = file
        .try_clone()
        .map_err(|error| ImageValidationError::io("file_clone", error.kind()))?;
    validate_image_reader(cloned, byte_size, allowed, limits)
}

/// 校验内存字节切片中的图片内容，不修改也不重编码原始字节。
///
/// 内部使用 [`Cursor`] 包装切片并委托 [`validate_image_reader`] 执行完整的魔数、尾标记与像素解码校验。
///
/// # Errors
///
/// 错误分类规则与 [`validate_image_file`] 一致。
pub fn validate_image_bytes(
    bytes: &[u8],
    allowed: &[ImageFormat],
    limits: &ImageLimits,
) -> Result<ValidatedImageInfo, ImageValidationError> {
    validate_image_reader(Cursor::new(bytes), bytes.len() as u64, allowed, limits)
}

/// 仅基于头部魔数（最多读取 12 字节）零解码嗅探图片格式，不触发任何像素分配或第三方解码器。
///
/// 适用于上传前置快速分流；注意魔数命中不代表容器或像素数据合法，入库前仍须调用
/// [`validate_image_file`] / [`validate_image_bytes`] 执行完整校验。
///
/// # Errors
///
/// 读取长度为 `0` 返回 [`ImageValidationError::EmptyInput`]；魔数无法识别返回
/// [`ImageValidationError::UnsupportedFormat`]；底层读取失败返回脱敏服务端 I/O 错误。
pub fn detect_image_format<R: Read>(reader: &mut R) -> Result<ImageFormat, ImageValidationError> {
    let mut header = [0_u8; 12];
    let len = read_prefix(reader, &mut header)?;
    if len == 0 {
        return Err(ImageValidationError::EmptyInput);
    }
    detect_format_slice(&header[..len])
}

/// 仅基于头部魔数零解码嗅探内存字节切片的图片格式，零第三方依赖且无像素分配。
///
/// # Errors
///
/// 空切片返回 [`ImageValidationError::EmptyInput`]；魔数无法识别返回
/// [`ImageValidationError::UnsupportedFormat`]。
pub fn detect_image_format_bytes(bytes: &[u8]) -> Result<ImageFormat, ImageValidationError> {
    if bytes.is_empty() {
        return Err(ImageValidationError::EmptyInput);
    }
    detect_format_slice(bytes)
}

/// 校验任意可定位读取流中的图片内容，并按 `byte_size` 执行流式边界与尾标记预检。
///
/// 内部使用 `BufReader` 按需流式读取，不会一次性把整个输入读入内存；所有格式在预检之后都会
/// 执行完整像素/帧/页/子图解码，确保不放行后半段损坏或隐藏炸弹的伪合法图片。
///
/// # Errors
///
/// 错误分类规则与 [`validate_image_file`] 一致。
pub fn validate_image_reader<R: Read + Seek>(
    reader: R,
    byte_size: u64,
    allowed: &[ImageFormat],
    limits: &ImageLimits,
) -> Result<ValidatedImageInfo, ImageValidationError> {
    if byte_size == 0 {
        return Err(ImageValidationError::EmptyInput);
    }

    let mut reader = BufReader::new(reader);
    reader
        .rewind()
        .map_err(|error| ImageValidationError::io("rewind_magic", error.kind()))?;
    let format = detect_format(&mut reader)?;

    if !allowed.contains(&format) {
        return Err(ImageValidationError::FormatNotAllowed { format });
    }
    if !format.is_enabled() {
        return Err(ImageValidationError::FormatFeatureDisabled { format });
    }

    // 魔数识别仅代表开头匹配，不能证明容器完整；先检查尾标记，再回到起点执行严格解码。
    if limits.require_strict_trailer() {
        validate_container_end(&mut reader, format, byte_size)?;
    }

    reader
        .rewind()
        .map_err(|error| ImageValidationError::io("rewind_decode", error.kind()))?;
    let (width, height) = dispatch_decode(reader, format, byte_size, limits)?;

    Ok(ValidatedImageInfo {
        format,
        mime_type: format.mime_type(),
        width,
        height,
    })
}

/// 依据文件头魔数识别受支持的图片格式，零第三方依赖以便 `--no-default-features` 下独立工作。
fn detect_format<R: Read>(reader: &mut R) -> Result<ImageFormat, ImageValidationError> {
    let mut header = [0_u8; 12];
    let len = read_prefix(reader, &mut header)?;
    detect_format_slice(&header[..len])
}

/// 从已读取的头部字节切片识别图片格式。
fn detect_format_slice(bytes: &[u8]) -> Result<ImageFormat, ImageValidationError> {
    if bytes.len() >= 3 && bytes[..3] == [0xff, 0xd8, 0xff] {
        Ok(ImageFormat::Jpeg)
    } else if bytes.len() >= 8 && bytes[..8] == PNG_MAGIC {
        Ok(ImageFormat::Png)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Ok(ImageFormat::Webp)
    } else if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        Ok(ImageFormat::Gif)
    } else if bytes.len() >= 2 && &bytes[..2] == b"BM" {
        Ok(ImageFormat::Bmp)
    } else if bytes.len() >= 4 && (&bytes[..4] == b"II*\0" || &bytes[..4] == b"MM\0*") {
        Ok(ImageFormat::Tiff)
    } else if bytes.len() >= 4 && bytes[..4] == [0x00, 0x00, 0x01, 0x00] {
        Ok(ImageFormat::Ico)
    } else {
        Err(ImageValidationError::UnsupportedFormat)
    }
}

/// 循环读取最多 `buf.len()` 字节，正确处理短读与 `Interrupted`，区分 EOF 与真实 I/O 失败。
fn read_prefix<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<usize, ImageValidationError> {
    let mut total = 0;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(read) => total += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(ImageValidationError::io("read_magic", error.kind())),
        }
    }
    Ok(total)
}

/// 对有固定尾标记的 PNG、JPEG 和 GIF 要求文件末尾完整，拒绝截断及尾随附加内容。
fn validate_container_end<R: Read + Seek>(
    reader: &mut R,
    format: ImageFormat,
    byte_size: u64,
) -> Result<(), ImageValidationError> {
    let expected: &[u8] = match format {
        ImageFormat::Png => &PNG_END,
        ImageFormat::Jpeg => &[0xff, 0xd9],
        ImageFormat::Gif => &[0x3b],
        ImageFormat::Webp | ImageFormat::Bmp | ImageFormat::Tiff | ImageFormat::Ico => {
            return Ok(());
        }
    };
    let expected_len = expected.len() as u64;
    if byte_size < expected_len {
        return Err(ImageValidationError::TruncatedOrInvalidTrailer { format });
    }
    reader
        .seek(SeekFrom::Start(byte_size - expected_len))
        .map_err(|error| ImageValidationError::io("seek_trailer", error.kind()))?;
    let mut tail = [0_u8; 12];
    reader
        .read_exact(&mut tail[..expected.len()])
        .map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                ImageValidationError::TruncatedOrInvalidTrailer { format }
            } else {
                ImageValidationError::io("read_trailer", error.kind())
            }
        })?;
    if &tail[..expected.len()] != expected {
        return Err(ImageValidationError::TruncatedOrInvalidTrailer { format });
    }
    Ok(())
}

/// 将已通过前置魔数与尾标记检查的流分发至对应格式的深层校验器。
#[allow(unused_variables)]
fn dispatch_decode<R: Read + Seek>(
    reader: BufReader<R>,
    format: ImageFormat,
    byte_size: u64,
    limits: &ImageLimits,
) -> Result<(u32, u32), ImageValidationError> {
    match format {
        #[cfg(feature = "jpeg")]
        ImageFormat::Jpeg => codec::validate_jpeg(reader, limits),
        #[cfg(feature = "png")]
        ImageFormat::Png => codec::validate_png(reader, limits),
        #[cfg(feature = "webp")]
        ImageFormat::Webp => webp::validate_webp(reader, byte_size, limits),
        #[cfg(feature = "gif")]
        ImageFormat::Gif => codec::validate_gif(reader, limits),
        #[cfg(feature = "bmp")]
        ImageFormat::Bmp => codec::validate_bmp(reader, limits),
        #[cfg(feature = "tiff")]
        ImageFormat::Tiff => tiff::validate_tiff(reader, byte_size, limits),
        #[cfg(feature = "ico")]
        ImageFormat::Ico => ico::validate_ico(reader, byte_size, limits),
        #[allow(unreachable_patterns)]
        other => Err(ImageValidationError::FormatFeatureDisabled { format: other }),
    }
}
