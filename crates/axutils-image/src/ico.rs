//! Windows ICO 容器目录预检、防重叠放大与全子图完整解码。

use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};

use image::{ImageDecoder, ImageFormat as ImageCrateFormat, ImageReader, codecs::png::PngDecoder};

use crate::{
    codec::{
        check_dimensions, decode_image, decode_limits, image_buffer, map_image_error,
        map_read_io_error,
    },
    error::ImageValidationError,
    types::{ImageFormat, ImageLimits},
    validator::{PNG_END, PNG_MAGIC},
};

/// 逐项验证 ICO 目录及全部子图，防止重叠引用放大解码成本，返回面积最大的子图尺寸。
pub(crate) fn validate_ico<R: Read + Seek>(
    mut reader: BufReader<R>,
    byte_size: u64,
    limits: &ImageLimits,
) -> Result<(u32, u32), ImageValidationError> {
    let mut header = [0_u8; 6];
    reader.read_exact(&mut header).map_err(read_error)?;
    let count = u16::from_le_bytes([header[4], header[5]]) as usize;
    if header[..4] != [0, 0, 1, 0] || count == 0 {
        return Err(invalid_ico("invalid_ico_header"));
    }
    if count > limits.max_frames() {
        return Err(ImageValidationError::FrameLimitExceeded {
            max_frames: limits.max_frames(),
        });
    }

    // 目录条数先受 max_frames 限制，并使用可失败预分配读取 16 字节固定条目。
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(count)
        .map_err(|_| ImageValidationError::OutOfMemory)?;
    for _ in 0..count {
        let mut entry = [0_u8; 16];
        reader.read_exact(&mut entry).map_err(read_error)?;
        entries.push(entry);
    }

    let directory_end = 6_u64 + count as u64 * 16;
    validate_entry_ranges(&entries, directory_end, byte_size)?;

    let mut largest = (0_u32, 0_u32);
    let mut total_pixels = 0_u64;

    for mut entry in entries {
        let length = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]);
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]);

        // 标准 ICO 解码器仅挑选单张最佳子图；逐项组装单子图容器以确保每张子图均完整解码。
        let mut bytes = image_buffer(u64::from(length) + 22, limits)?;
        bytes[..6].copy_from_slice(&[0, 0, 1, 0, 1, 0]);
        entry[12..16].copy_from_slice(&22_u32.to_le_bytes());
        bytes[6..22].copy_from_slice(&entry);

        reader
            .seek(SeekFrom::Start(u64::from(offset)))
            .map_err(|error| ImageValidationError::io("ico_seek", error.kind()))?;
        reader.read_exact(&mut bytes[22..]).map_err(read_error)?;

        let payload = &bytes[22..];
        if payload.starts_with(&PNG_MAGIC) {
            validate_ico_png_entry(payload, &entry, limits)?;
        }

        let mut image_reader = ImageReader::with_format(Cursor::new(bytes), ImageCrateFormat::Ico);
        image_reader.limits(decode_limits(limits));
        let decoder = image_reader
            .into_decoder()
            .map_err(|error| map_image_error(ImageFormat::Ico, error, limits))?;
        let dimensions = decode_image(decoder, ImageFormat::Ico, limits)?;

        let entry_pixels = check_dimensions(dimensions, limits)?;
        total_pixels = total_pixels.checked_add(entry_pixels).ok_or(
            ImageValidationError::TotalPixelLimitExceeded {
                max_total_pixels: limits.max_total_pixels(),
            },
        )?;
        if total_pixels > limits.max_total_pixels() {
            return Err(ImageValidationError::TotalPixelLimitExceeded {
                max_total_pixels: limits.max_total_pixels(),
            });
        }
        if u64::from(dimensions.0) * u64::from(dimensions.1)
            > u64::from(largest.0) * u64::from(largest.1)
        {
            largest = dimensions;
        }
    }

    Ok(largest)
}

/// 校验所有子图范围均位于目录之后且文件之内，同时拒绝任何数据区重叠或总长超额放大。
fn validate_entry_ranges(
    entries: &[[u8; 16]],
    directory_end: u64,
    byte_size: u64,
) -> Result<(), ImageValidationError> {
    let mut ranges = Vec::new();
    ranges
        .try_reserve_exact(entries.len())
        .map_err(|_| ImageValidationError::OutOfMemory)?;
    let mut total_encoded_bytes = 0_u64;
    let payload_capacity = byte_size.saturating_sub(directory_end);

    for entry in entries {
        let length = u64::from(u32::from_le_bytes([
            entry[8], entry[9], entry[10], entry[11],
        ]));
        let offset = u64::from(u32::from_le_bytes([
            entry[12], entry[13], entry[14], entry[15],
        ]));
        let Some(end) = offset.checked_add(length) else {
            return Err(invalid_ico("entry_range_overflow"));
        };
        if length == 0 || offset < directory_end || end > byte_size {
            return Err(invalid_ico("entry_out_of_bounds"));
        }
        total_encoded_bytes = total_encoded_bytes
            .checked_add(length)
            .ok_or_else(|| invalid_ico("overlapping_entry_data"))?;
        if total_encoded_bytes > payload_capacity {
            return Err(invalid_ico("overlapping_entry_data"));
        }
        ranges.push((offset, end));
    }

    // 排序后检查相邻区间是否重叠，防止即使文件带尾部填充仍通过重叠偏移复用同一载荷。
    ranges.sort_unstable_by_key(|&(start, _)| start);
    for pair in ranges.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err(invalid_ico("overlapping_entry_data"));
        }
    }
    Ok(())
}

/// 预检 ICO 内嵌 PNG 子图：校验尾标记、拒绝 APNG，并确保解码尺寸与目录条目声明严格一致。
fn validate_ico_png_entry(
    payload: &[u8],
    entry: &[u8; 16],
    limits: &ImageLimits,
) -> Result<(), ImageValidationError> {
    if limits.require_strict_trailer() && !payload.ends_with(&PNG_END) {
        return Err(ImageValidationError::TruncatedOrInvalidTrailer {
            format: ImageFormat::Ico,
        });
    }
    // ICO facade 构造内嵌 PNG 时默认预算较宽；先用受限 PngDecoder 校验头、元数据与 APNG 标志。
    let decoder = PngDecoder::with_limits(Cursor::new(payload), decode_limits(limits))
        .map_err(|error| map_image_error(ImageFormat::Ico, error, limits))?;
    if decoder
        .is_apng()
        .map_err(|error| map_image_error(ImageFormat::Ico, error, limits))?
    {
        return Err(invalid_ico("apng_entry_unsupported"));
    }
    let expected = (
        if entry[0] == 0 {
            256
        } else {
            u32::from(entry[0])
        },
        if entry[1] == 0 {
            256
        } else {
            u32::from(entry[1])
        },
    );
    if decoder.dimensions() != expected {
        return Err(invalid_ico("png_entry_dimensions_mismatch"));
    }
    Ok(())
}

/// 构造 ICO 容器结构非法错误。
const fn invalid_ico(reason: &'static str) -> ImageValidationError {
    ImageValidationError::InvalidContainer {
        format: ImageFormat::Ico,
        reason,
    }
}

/// 将读取阶段 EOF 归类为容器损坏，非 EOF 保留服务端 I/O 故障分类。
fn read_error(error: io::Error) -> ImageValidationError {
    map_read_io_error(ImageFormat::Ico, "ico_read", "unexpected_eof", error)
}
