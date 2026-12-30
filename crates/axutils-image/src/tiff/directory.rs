//! 经典 TIFF 头部字节序、IFD 链表成环检测、标签内存展开预算与首页尺寸流式预检。

use std::{
    io::{BufReader, Read, Seek, SeekFrom},
    mem::size_of,
};

use tiff::decoder::ifd::Value as IfdValue;

use super::{ensure_range, invalid_tiff, read_error};
use crate::{codec::check_dimensions, error::ImageValidationError, types::ImageLimits};

/// 流式扫描经典 TIFF 的 IFD 链，检测成环、页数超限、非法偏移以及 `Vec<Value>` 展开内存炸弹。
pub(super) fn validate_directories<R: Read + Seek>(
    reader: &mut BufReader<R>,
    byte_size: u64,
    limits: &ImageLimits,
) -> Result<(), ImageValidationError> {
    let mut header = [0_u8; 8];
    reader.read_exact(&mut header).map_err(read_error)?;
    let little = match &header[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return Err(invalid_tiff("invalid_byte_order")),
    };
    if integer(&header[2..4], little) != 42 {
        return Err(invalid_tiff("invalid_tiff_magic"));
    }

    let mut next = integer(&header[4..8], little);
    let mut visited = Vec::new();
    let mut metadata_budget = 0_u64;

    while next != 0 {
        if visited.contains(&next) {
            return Err(invalid_tiff("ifd_cycle"));
        }
        if visited.len() >= limits.max_frames() {
            return Err(ImageValidationError::FrameLimitExceeded {
                max_frames: limits.max_frames(),
            });
        }
        visited.push(next);

        ensure_range(next, 2, byte_size)?;
        reader
            .seek(SeekFrom::Start(next))
            .map_err(|error| ImageValidationError::io("tiff_ifd_seek", error.kind()))?;
        let entries = read_integer(reader, 2, little)?;
        let directory_size = entries
            .checked_mul(12)
            .and_then(|size| size.checked_add(6))
            .ok_or_else(|| invalid_tiff("ifd_size_overflow"))?;
        ensure_range(next, directory_size, byte_size)?;

        for _ in 0..entries {
            let mut entry = [0_u8; 12];
            reader.read_exact(&mut entry).map_err(read_error)?;
            let value_width = match integer(&entry[2..4], little) {
                1 | 2 | 6 | 7 => 1_u64,
                3 | 8 => 2_u64,
                4 | 9 | 11 | 13 => 4_u64,
                5 | 10 | 12 | 16 | 17 | 18 => 8_u64,
                _ => return Err(invalid_tiff("unknown_tag_type")),
            };
            let value_count = integer(&entry[4..8], little);
            // 后端按 IfdValue 枚举展开每个元素；单字节小类型声明大 count 也会造成成倍内存放大。
            let expanded = value_count
                .checked_mul(size_of::<IfdValue>() as u64)
                .ok_or(ImageValidationError::AllocLimitExceeded {
                    required: None,
                    limit: limits.max_metadata_bytes(),
                })?;
            if expanded > limits.max_metadata_bytes() {
                return Err(ImageValidationError::AllocLimitExceeded {
                    required: Some(expanded),
                    limit: limits.max_metadata_bytes(),
                });
            }
            metadata_budget = metadata_budget.checked_add(expanded).ok_or(
                ImageValidationError::AllocLimitExceeded {
                    required: None,
                    limit: limits.max_alloc_bytes(),
                },
            )?;
            if metadata_budget > limits.max_alloc_bytes() {
                return Err(ImageValidationError::AllocLimitExceeded {
                    required: Some(metadata_budget),
                    limit: limits.max_alloc_bytes(),
                });
            }

            let value_bytes = value_count
                .checked_mul(value_width)
                .ok_or_else(|| invalid_tiff("tag_bytes_overflow"))?;
            if value_bytes > 4 {
                let offset = integer(&entry[8..12], little);
                ensure_range(offset, value_bytes, byte_size)?;
            }
            if matches!(integer(&entry[..2], little), 256 | 257) {
                validate_directory_dimension(
                    reader,
                    &entry,
                    little,
                    value_count,
                    value_width,
                    limits,
                )?;
            }
        }
        next = read_integer(reader, 4, little)?;
    }

    if visited.is_empty() {
        return Err(invalid_tiff("empty_ifd_chain"));
    }
    Ok(())
}

/// 在 `Decoder::new` 构造前提前验证 `ImageWidth`/`ImageLength` 标签值，避免后端按超大尺寸预分配条带表。
fn validate_directory_dimension<R: Read + Seek>(
    reader: &mut BufReader<R>,
    entry: &[u8; 12],
    little: bool,
    count: u64,
    width: u64,
    limits: &ImageLimits,
) -> Result<(), ImageValidationError> {
    if count != 1 || !matches!(integer(&entry[2..4], little), 1 | 3 | 4 | 13 | 16 | 18) {
        return Err(invalid_tiff("invalid_dimension_tag"));
    }
    let value = if width <= 4 {
        integer(&entry[8..8 + width as usize], little)
    } else {
        // 读取外部 8 字节尺寸后恢复游标，保持外层 IFD 逐项扫描连续。
        let resume = reader
            .stream_position()
            .map_err(|error| ImageValidationError::io("tiff_stream_pos", error.kind()))?;
        reader
            .seek(SeekFrom::Start(integer(&entry[8..12], little)))
            .map_err(|error| ImageValidationError::io("tiff_dim_seek", error.kind()))?;
        let value = read_integer(reader, 8, little)?;
        reader
            .seek(SeekFrom::Start(resume))
            .map_err(|error| ImageValidationError::io("tiff_dim_resume", error.kind()))?;
        value
    };
    let dim = u32::try_from(value).map_err(|_| ImageValidationError::DimensionLimitExceeded {
        width: u32::MAX,
        height: 1,
        max_side: limits.max_side(),
        max_pixels: limits.max_pixels(),
    })?;
    check_dimensions((dim, 1), limits)?;
    Ok(())
}

/// 按 TIFF 声明的字节序将最多 8 字节无符号整数零扩展为 `u64`。
fn integer(bytes: &[u8], little: bool) -> u64 {
    let mut value = [0_u8; 8];
    if little {
        value[..bytes.len()].copy_from_slice(bytes);
        u64::from_le_bytes(value)
    } else {
        value[8 - bytes.len()..].copy_from_slice(bytes);
        u64::from_be_bytes(value)
    }
}

/// 读取固定宽度 TIFF 整数。
fn read_integer(
    reader: &mut impl Read,
    size: usize,
    little: bool,
) -> Result<u64, ImageValidationError> {
    let mut bytes = [0_u8; 8];
    reader.read_exact(&mut bytes[..size]).map_err(read_error)?;
    Ok(integer(&bytes[..size], little))
}

#[cfg(test)]
mod tests {
    use std::io::{BufReader, Cursor};

    use super::validate_directories;
    use crate::{
        error::ImageValidationError,
        types::{ImageFormat, ImageLimits},
    };

    #[test]
    fn rejects_invalid_byte_order_and_magic() {
        let limits = ImageLimits::default();

        let bad_order = b"XX*\x00\x08\x00\x00\x00";
        let mut reader = BufReader::new(Cursor::new(bad_order.as_slice()));
        assert_eq!(
            validate_directories(&mut reader, bad_order.len() as u64, &limits),
            Err(ImageValidationError::InvalidContainer {
                format: ImageFormat::Tiff,
                reason: "invalid_byte_order",
            })
        );

        let bad_magic = b"II+\x00\x08\x00\x00\x00";
        let mut reader = BufReader::new(Cursor::new(bad_magic.as_slice()));
        assert_eq!(
            validate_directories(&mut reader, bad_magic.len() as u64, &limits),
            Err(ImageValidationError::InvalidContainer {
                format: ImageFormat::Tiff,
                reason: "invalid_tiff_magic",
            })
        );
    }
}
