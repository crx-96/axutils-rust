//! 经典 TIFF 的 IFD 目录、元数据展开预算、分块与内嵌 JPEG 预检及全页解码。

use std::{
    io::{self, BufReader, Cursor, Read, Seek, SeekFrom},
    mem::size_of,
};

use tiff::{
    TiffError,
    decoder::{ChunkType, Decoder, Limits as TiffLimits, ifd::Value as IfdValue},
    tags::Tag,
};
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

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
    validate_directories(&mut reader, byte_size, limits)?;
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

        validate_chunks(&mut decoder, byte_size, limits)?;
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

/// 校验当前页 Tile/Strip 编码分块的尺寸与字节预算，并在 JPEG 压缩时预检每个内嵌分块。
fn validate_chunks<R: Read + Seek>(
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

/// 流式扫描经典 TIFF 的 IFD 链，检测成环、页数超限、非法偏移以及 `Vec<Value>` 展开内存炸弹。
fn validate_directories<R: Read + Seek>(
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

/// 校验 `[offset, offset + size)` 位于 `[0, length]` 之内且不发生整数溢出。
fn ensure_range(offset: u64, size: u64, length: u64) -> Result<(), ImageValidationError> {
    if offset.checked_add(size).is_none_or(|end| end > length) {
        Err(invalid_tiff("range_out_of_bounds"))
    } else {
        Ok(())
    }
}

/// 构造 TIFF 容器或元数据非法错误。
const fn invalid_tiff(reason: &'static str) -> ImageValidationError {
    ImageValidationError::InvalidContainer {
        format: ImageFormat::Tiff,
        reason,
    }
}

/// 将读取阶段 EOF 归类为容器损坏，非 EOF 保留服务端 I/O 故障分类。
fn read_error(error: io::Error) -> ImageValidationError {
    map_read_io_error(ImageFormat::Tiff, "tiff_read", "unexpected_eof", error)
}

/// 将 `tiff` 后端错误脱敏并映射为统一的 [`ImageValidationError`]。
fn map_tiff_error(error: TiffError, limits: &ImageLimits) -> ImageValidationError {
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
