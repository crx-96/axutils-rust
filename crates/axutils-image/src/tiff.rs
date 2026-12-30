//! 经典 TIFF 的 IFD 目录、元数据展开预算、分块与内嵌 JPEG 预检及全页解码。

mod chunks;
mod directory;

use std::io::{self, BufReader, Read, Seek};

use tiff::{
    TiffError,
    decoder::{Decoder, Limits as TiffLimits},
};

use crate::{
    codec::{check_dimensions, image_buffer, map_read_io_error},
    error::ImageValidationError,
    types::{ImageFormat, ImageLimits},
};

/// 预检经典 TIFF 的 IFD 链、标签内存预算、Tile/Strip 分块与内嵌 JPEG 后完整解码所有页面。
pub(crate) fn validate_tiff<R: Read + Seek>(
    mut reader: BufReader<R>,
    byte_size: u64,
    limits: &ImageLimits,
) -> Result<(u32, u32), ImageValidationError> {
    // tiff 0.11 的 Decoder::new 会立刻解析首页 IFD，with_limits 无法保护构造期；必须先行流式预检。
    directory::validate_directories(&mut reader, byte_size, limits)?;
    reader
        .rewind()
        .map_err(|error| ImageValidationError::io("tiff_rewind", error.kind()))?;

    let mut tiff_limits = TiffLimits::default();
    tiff_limits.decoding_buffer_size = limits.max_alloc_bytes() as usize;
    tiff_limits.intermediate_buffer_size = limits.max_alloc_bytes() as usize;
    tiff_limits.ifd_value_size = limits.max_metadata_bytes() as usize;

    let mut decoder = Decoder::new(reader)
        .map_err(|error| map_tiff_error(error, limits))?
        .with_limits(tiff_limits);
    let first_dimensions = decoder
        .dimensions()
        .map_err(|error| map_tiff_error(error, limits))?;

    let mut count = 0_usize;
    let mut pixels = 0_u64;
    // 必须逐页校验并完整解码，不能因首页正常而放行后续隐藏或损坏页面。
    loop {
        count += 1;
        if count > limits.max_frames() {
            return Err(ImageValidationError::FrameLimitExceeded {
                max_frames: limits.max_frames(),
            });
        }
        let page_dims = decoder
            .dimensions()
            .map_err(|error| map_tiff_error(error, limits))?;
        let page_pixels = check_dimensions(page_dims, limits)?;
        pixels = pixels.checked_add(page_pixels).ok_or(
            ImageValidationError::TotalPixelLimitExceeded {
                max_total_pixels: limits.max_total_pixels(),
            },
        )?;
        if pixels > limits.max_total_pixels() {
            return Err(ImageValidationError::TotalPixelLimitExceeded {
                max_total_pixels: limits.max_total_pixels(),
            });
        }

        chunks::validate_chunks(&mut decoder, byte_size, limits)?;
        // complete_len 覆盖全部颜色平面，避免只解码首平面遗漏后续平面损坏。
        let layout = decoder
            .image_buffer_layout()
            .map_err(|error| map_tiff_error(error, limits))?;
        let mut buffer = image_buffer(layout.complete_len as u64, limits)?;
        decoder
            .read_image_bytes(&mut buffer)
            .map_err(|error| map_tiff_error(error, limits))?;

        if !decoder.more_images() {
            break;
        }
        decoder
            .next_image()
            .map_err(|error| map_tiff_error(error, limits))?;
    }

    Ok(first_dimensions)
}

/// 校验 `[offset, offset + size)` 位于 `[0, length]` 之内且不发生整数溢出。
pub(super) fn ensure_range(
    offset: u64,
    size: u64,
    length: u64,
) -> Result<(), ImageValidationError> {
    if offset.checked_add(size).is_none_or(|end| end > length) {
        Err(invalid_tiff("range_out_of_bounds"))
    } else {
        Ok(())
    }
}

/// 构造 TIFF 容器或元数据非法错误。
pub(super) const fn invalid_tiff(reason: &'static str) -> ImageValidationError {
    ImageValidationError::InvalidContainer {
        format: ImageFormat::Tiff,
        reason,
    }
}

/// 将读取阶段 EOF 归类为容器损坏，非 EOF 保留服务端 I/O 故障分类。
pub(super) fn read_error(error: io::Error) -> ImageValidationError {
    map_read_io_error(ImageFormat::Tiff, "tiff_read", "unexpected_eof", error)
}

/// 将 `tiff` 后端错误脱敏并映射为统一的 [`ImageValidationError`]。
pub(super) fn map_tiff_error(error: TiffError, limits: &ImageLimits) -> ImageValidationError {
    match error {
        TiffError::IoError(io_error) => {
            if io_error.kind() == io::ErrorKind::UnexpectedEof {
                ImageValidationError::DecodeFailed {
                    format: ImageFormat::Tiff,
                }
            } else {
                ImageValidationError::io("tiff_decode_read", io_error.kind())
            }
        }
        TiffError::LimitsExceeded => ImageValidationError::AllocLimitExceeded {
            required: None,
            limit: limits.max_alloc_bytes(),
        },
        _ => ImageValidationError::DecodeFailed {
            format: ImageFormat::Tiff,
        },
    }
}
