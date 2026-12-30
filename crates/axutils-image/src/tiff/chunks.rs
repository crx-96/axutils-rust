//! TIFF 单页 Tile/Strip 编码分块预算校验与内嵌 JPEG 分块头尺寸预检。

use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};

use tiff::{
    decoder::{ChunkType, Decoder},
    tags::Tag,
};
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

use super::{ensure_range, invalid_tiff, map_tiff_error, read_error};
use crate::{
    codec::check_dimensions,
    error::ImageValidationError,
    types::{ImageFormat, ImageLimits},
};

/// 校验当前页 Tile/Strip 编码分块的尺寸与字节预算，并在 JPEG 压缩时预检每个内嵌分块。
pub(super) fn validate_chunks<R: Read + Seek>(
    decoder: &mut Decoder<BufReader<R>>,
    byte_size: u64,
    limits: &ImageLimits,
) -> Result<(), ImageValidationError> {
    let tiled = decoder.get_chunk_type() == ChunkType::Tile;
    let (width, mut height) = decoder.chunk_dimensions();
    if !tiled {
        // 条带高度（RowsPerStrip）可为大于图高的标准哨兵值，实际只需按页高截断。
        let page_height = decoder
            .dimensions()
            .map_err(|error| map_tiff_error(error, limits))?
            .1;
        height = height.min(page_height);
    }
    check_dimensions((width, height), limits)?;

    // 编码分块内存取决于样本数与位深，防止小逻辑画布配巨型 Tile 或多额外样本绕过预算。
    let samples = decoder
        .find_tag_unsigned::<u64>(Tag::SamplesPerPixel)
        .map_err(|error| map_tiff_error(error, limits))?
        .unwrap_or(1);
    let bits = decoder
        .find_tag_unsigned_vec::<u64>(Tag::BitsPerSample)
        .map_err(|error| map_tiff_error(error, limits))?
        .unwrap_or_else(|| vec![1]);
    let max_bits = bits
        .into_iter()
        .max()
        .ok_or_else(|| invalid_tiff("empty_bits_per_sample"))?;
    let encoded_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|value| value.checked_mul(samples))
        .and_then(|value| value.checked_mul(max_bits))
        .map(|value| value.div_ceil(8))
        .ok_or_else(|| invalid_tiff("chunk_size_overflow"))?;
    if encoded_bytes > limits.max_alloc_bytes() {
        return Err(ImageValidationError::AllocLimitExceeded {
            required: Some(encoded_bytes),
            limit: limits.max_alloc_bytes(),
        });
    }

    // TIFF 后端在 JPEG（Compression = 7）分块解码时使用自身默认尺寸上限；
    // 先按同样规则拼接 JPEGTables 并解析头尺寸，要求与分块尺寸严格一致。
    if decoder
        .find_tag_unsigned::<u16>(Tag::Compression)
        .map_err(|error| map_tiff_error(error, limits))?
        == Some(7)
    {
        validate_jpeg_chunks(decoder, tiled, byte_size, limits)?;
    }
    Ok(())
}

/// 按 `tiff` 后端相同的 `JPEGTables` 拼接规则预检每个内嵌 JPEG 分块的真实头尺寸。
fn validate_jpeg_chunks<R: Read + Seek>(
    decoder: &mut Decoder<BufReader<R>>,
    tiled: bool,
    byte_size: u64,
    limits: &ImageLimits,
) -> Result<(), ImageValidationError> {
    let (offset_tag, length_tag) = if tiled {
        (Tag::TileOffsets, Tag::TileByteCounts)
    } else {
        (Tag::StripOffsets, Tag::StripByteCounts)
    };
    let offsets = decoder
        .get_tag_u64_vec(offset_tag)
        .map_err(|error| map_tiff_error(error, limits))?;
    let lengths = decoder
        .get_tag_u64_vec(length_tag)
        .map_err(|error| map_tiff_error(error, limits))?;
    if offsets.len() != lengths.len() {
        return Err(invalid_tiff("jpeg_chunk_table_mismatch"));
    }
    let tables = decoder
        .find_tag(Tag::JPEGTables)
        .map_err(|error| map_tiff_error(error, limits))?
        .map(|value| {
            value
                .into_u8_vec()
                .map_err(|error| map_tiff_error(error, limits))
        })
        .transpose()?;

    let mut ranges = Vec::new();
    ranges
        .try_reserve_exact(offsets.len())
        .map_err(|_| ImageValidationError::OutOfMemory)?;
    for (&offset, &size) in offsets.iter().zip(&lengths) {
        ensure_range(offset, size, byte_size)?;
        if size > 0 {
            let end = offset
                .checked_add(size)
                .ok_or_else(|| invalid_tiff("jpeg_chunk_size_overflow"))?;
            ranges.push((offset, end));
        }
    }
    ranges.sort_unstable_by_key(|&(start, _)| start);
    let mut prev_end = 0_u64;
    for &(start, end) in &ranges {
        if start < prev_end {
            return Err(invalid_tiff("overlapping_jpeg_chunks"));
        }
        prev_end = end;
    }

    let mut cumulative_bytes = 0_u64;
    let mut bytes = Vec::new();
    for (index, (&offset, &size)) in offsets.iter().zip(&lengths).enumerate() {
        let expected = if tiled {
            decoder.chunk_dimensions()
        } else {
            let chunk_index =
                u32::try_from(index).map_err(|_| invalid_tiff("chunk_index_overflow"))?;
            decoder.chunk_data_dimensions(chunk_index)
        };
        // 共享 JPEGTables 去掉末尾 2 字节 EOI，分块数据去掉开头 2 字节 SOI，拼成完整 JPEG 头。
        let (prefix, skip) = match tables.as_deref() {
            Some(tables) if tables.len() >= 2 && size >= 2 => (&tables[..tables.len() - 2], 2_u64),
            Some(_) => return Err(invalid_tiff("invalid_jpeg_tables")),
            None => (&[][..], 0_u64),
        };
        let total_len = (prefix.len() as u64)
            .checked_add(size - skip)
            .ok_or_else(|| invalid_tiff("jpeg_chunk_size_overflow"))?;
        cumulative_bytes = cumulative_bytes.checked_add(total_len).ok_or(
            ImageValidationError::AllocLimitExceeded {
                required: None,
                limit: limits.max_alloc_bytes(),
            },
        )?;
        if cumulative_bytes > limits.max_alloc_bytes() {
            return Err(ImageValidationError::AllocLimitExceeded {
                required: Some(cumulative_bytes),
                limit: limits.max_alloc_bytes(),
            });
        }
        let target_len =
            usize::try_from(total_len).map_err(|_| ImageValidationError::AllocLimitExceeded {
                required: Some(total_len),
                limit: limits.max_alloc_bytes(),
            })?;
        bytes.clear();
        if bytes.capacity() < target_len {
            bytes
                .try_reserve_exact(target_len - bytes.len())
                .map_err(|_| ImageValidationError::OutOfMemory)?;
        }
        bytes.resize(target_len, 0);
        bytes[..prefix.len()].copy_from_slice(prefix);
        let inner = decoder.inner();
        inner
            .seek(SeekFrom::Start(offset + skip))
            .map_err(|error| ImageValidationError::io("tiff_jpeg_seek", error.kind()))?;
        inner
            .read_exact(&mut bytes[prefix.len()..])
            .map_err(read_error)?;

        let options = DecoderOptions::default()
            .set_max_width(limits.max_side() as usize)
            .set_max_height(limits.max_side() as usize)
            .jpeg_set_max_scans(limits.max_jpeg_scans());
        let mut jpeg = JpegDecoder::new_with_options(Cursor::new(&bytes[..]), options);
        jpeg.decode_headers()
            .map_err(|_| ImageValidationError::DecodeFailed {
                format: ImageFormat::Tiff,
            })?;
        if jpeg.dimensions() != Some((expected.0 as usize, expected.1 as usize)) {
            return Err(invalid_tiff("embedded_jpeg_dimensions_mismatch"));
        }
    }
    Ok(())
}
