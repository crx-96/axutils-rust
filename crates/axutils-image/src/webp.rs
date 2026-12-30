//! WebP 容器与内嵌 VP8/VP8L 码流尺寸预检，以及完整静态/动画解码。
//!
//! `image-webp` 在解码 VP8 帧之后才核对内嵌尺寸，因此必须在像素解码前先证明每个内嵌码流
//! 尺寸与外层画布或 `ANMF` 帧头一致，同时禁止 `ANMF` 内夹带 `ALPH` 后的非法块。

use std::io::{BufReader, Read, Seek, SeekFrom};

use image::{AnimationDecoder, ImageDecoder, codecs::webp::WebPDecoder};

use crate::{
    codec::{
        check_animated_dimensions, check_dimensions, decode_image, decode_limits, map_image_error,
        map_read_io_error, validate_frames,
    },
    error::ImageValidationError,
    types::{ImageFormat, ImageLimits},
};

/// 已通过父边界校验的 RIFF 块位置元数据（相对文件起点偏移）。
struct Chunk {
    /// 四字节块类型标识（FourCC），如 `VP8X`、`ANMF`、`ALPH`、`VP8 `、`VP8L`。
    kind: [u8; 4],
    /// 块数据起始偏移（不含 8 字节 RIFF 块头）。
    start: u64,
    /// 块数据排他结束偏移（不含奇数长度填充字节）。
    end: u64,
    /// 包含偶数字节对齐填充后的下一块起点。
    next: u64,
}

/// 先流式预检 WebP RIFF 容器与全部内嵌码流尺寸，再交给解码器完整解码像素或动画帧。
pub(crate) fn validate_webp<R: Read + Seek>(
    mut reader: BufReader<R>,
    byte_size: u64,
    limits: &ImageLimits,
) -> Result<(u32, u32), ImageValidationError> {
    validate_container(&mut reader, byte_size, limits)?;
    reader
        .rewind()
        .map_err(|error| ImageValidationError::io("webp_rewind", error.kind()))?;
    let mut decoder = WebPDecoder::new(reader)
        .map_err(|error| map_image_error(ImageFormat::Webp, error, limits))?;
    let dimensions = decoder.dimensions();
    decoder
        .set_limits(decode_limits(limits))
        .map_err(|error| map_image_error(ImageFormat::Webp, error, limits))?;
    if decoder.has_animation() {
        check_animated_dimensions(dimensions, limits)?;
        validate_frames(decoder.into_frames(), ImageFormat::Webp, limits)?;
    } else {
        decode_image(decoder, ImageFormat::Webp, limits)?;
    }
    Ok(dimensions)
}

/// 只读取固定长度块头，未知顶层元数据块按已验证边界跳过；拒绝恶意画布与越界/错配帧。
fn validate_container<R: Read + Seek>(
    reader: &mut R,
    length: u64,
    limits: &ImageLimits,
) -> Result<(), ImageValidationError> {
    let header = read_header::<12>(reader)?;
    let riff_size = u64::from(u32::from_le_bytes([
        header[4], header[5], header[6], header[7],
    ]));
    if &header[..4] != b"RIFF" || &header[8..] != b"WEBP" || riff_size + 8 != length {
        return Err(invalid_container("invalid_riff_header"));
    }

    let mut position = 12_u64;
    let mut canvas: Option<(u32, u32)> = None;
    let mut animated = false;
    let mut images = 0_usize;
    let mut frames = 0_usize;

    while position < length {
        let chunk = read_chunk(reader, position, length)?;
        match &chunk.kind {
            b"VP8X" => {
                if position != 12 || chunk.end - chunk.start != 10 {
                    return Err(invalid_container("invalid_vp8x_chunk"));
                }
                let extended = read_header::<10>(reader)?;
                // VP8X 宽高按实际值减一存储，第 1 位标记是否为动画 WebP。
                let dims = (uint24(&extended[4..7]) + 1, uint24(&extended[7..10]) + 1);
                animated = extended[0] & 2 != 0;
                if animated {
                    check_animated_dimensions(dims, limits)?;
                } else {
                    check_dimensions(dims, limits)?;
                }
                canvas = Some(dims);
            }
            b"VP8 " | b"VP8L" => {
                if animated || images != 0 {
                    return Err(invalid_container("unexpected_image_chunk"));
                }
                let dimensions = bitstream_dimensions(reader, &chunk)?;
                check_dimensions(dimensions, limits)?;
                if canvas.is_some_and(|expected| expected != dimensions) {
                    return Err(invalid_container("dimensions_mismatch"));
                }
                canvas = Some(dimensions);
                images += 1;
            }
            b"ANMF" => {
                if !animated {
                    return Err(invalid_container("anmf_without_animation_flag"));
                }
                frames += 1;
                if frames > limits.max_frames() {
                    return Err(ImageValidationError::FrameLimitExceeded {
                        max_frames: limits.max_frames(),
                    });
                }
                let canvas_dims = canvas.ok_or_else(|| invalid_container("missing_vp8x_canvas"))?;
                validate_frame(reader, &chunk, canvas_dims)?;
            }
            _ => {}
        }
        position = chunk.next;
    }

    if (animated && frames == 0) || (!animated && images != 1) {
        return Err(invalid_container("missing_image_payload"));
    }
    Ok(())
}

/// 校验单个 `ANMF` 动画帧位于画布范围内，且内部仅含单个图像块或 `ALPH + VP8 ` 组合。
fn validate_frame<R: Read + Seek>(
    reader: &mut R,
    chunk: &Chunk,
    canvas: (u32, u32),
) -> Result<(), ImageValidationError> {
    if chunk.end - chunk.start < 16 {
        return Err(invalid_container("truncated_anmf_header"));
    }
    let header = read_header::<16>(reader)?;
    let offset_x = uint24(&header[..3]) * 2;
    let offset_y = uint24(&header[3..6]) * 2;
    let dimensions = (uint24(&header[6..9]) + 1, uint24(&header[9..12]) + 1);

    // 坐标和尺寸均源自 24 位无符号整数，乘 2 与相加均不会溢出 u32，但仍须严格落在画布之内。
    if offset_x + dimensions.0 > canvas.0 || offset_y + dimensions.1 > canvas.1 {
        return Err(invalid_container("anmf_out_of_canvas"));
    }

    let mut position = chunk.start + 16;
    let mut images = 0_usize;
    let mut alpha = false;
    while position < chunk.end {
        let subchunk = read_chunk(reader, position, chunk.end)?;
        match &subchunk.kind {
            b"ALPH" if !alpha && images == 0 => alpha = true,
            b"VP8 " | b"VP8L" => {
                images += 1;
                if images != 1
                    || (alpha && &subchunk.kind != b"VP8 ")
                    || bitstream_dimensions(reader, &subchunk)? != dimensions
                {
                    return Err(invalid_container("anmf_bitstream_mismatch"));
                }
            }
            // 解码器遇到 ALPH 后直接将下一块当作 VP8 处理，必须禁止中间夹带未知或重复块。
            _ => return Err(invalid_container("unexpected_anmf_subchunk")),
        }
        position = subchunk.next;
    }

    if images != 1 {
        return Err(invalid_container("anmf_missing_image"));
    }
    Ok(())
}

/// 直接解析 `VP8 ` 或 `VP8L` 固定头中的真实像素尺寸，在解码器分配前发现尺寸伪造。
fn bitstream_dimensions<R: Read>(
    reader: &mut R,
    chunk: &Chunk,
) -> Result<(u32, u32), ImageValidationError> {
    let dimensions = if &chunk.kind == b"VP8 " {
        if chunk.end - chunk.start < 10 {
            return Err(invalid_container("truncated_vp8_header"));
        }
        let header = read_header::<10>(reader)?;
        if header[0] & 1 != 0 || header[3..6] != [0x9d, 0x01, 0x2a] {
            return Err(invalid_container("invalid_vp8_keyframe"));
        }
        // VP8 宽高字段低 14 位为像素尺寸，高 2 位为缩放因子。
        (
            u32::from(u16::from_le_bytes([header[6], header[7]]) & 0x3fff),
            u32::from(u16::from_le_bytes([header[8], header[9]]) & 0x3fff),
        )
    } else {
        if chunk.end - chunk.start < 5 {
            return Err(invalid_container("truncated_vp8l_header"));
        }
        let header = read_header::<5>(reader)?;
        let packed = u32::from_le_bytes([header[1], header[2], header[3], header[4]]);
        if header[0] != 0x2f || packed >> 29 != 0 {
            return Err(invalid_container("invalid_vp8l_signature"));
        }
        // VP8L 将宽减一与高减一连续打包为两个 14 位无符号整数字段。
        ((packed & 0x3fff) + 1, ((packed >> 14) & 0x3fff) + 1)
    };
    if dimensions.0 == 0 || dimensions.1 == 0 {
        return Err(invalid_container("zero_bitstream_dimensions"));
    }
    Ok(dimensions)
}

/// 定位并解析 8 字节 RIFF 块头，验证数据区和偶数字节填充均未越过父块边界。
fn read_chunk<R: Read + Seek>(
    reader: &mut R,
    position: u64,
    parent_end: u64,
) -> Result<Chunk, ImageValidationError> {
    if parent_end.saturating_sub(position) < 8 {
        return Err(invalid_container("truncated_chunk_header"));
    }
    reader
        .seek(SeekFrom::Start(position))
        .map_err(|error| ImageValidationError::io("webp_seek", error.kind()))?;
    let header = read_header::<8>(reader)?;
    let size = u64::from(u32::from_le_bytes([
        header[4], header[5], header[6], header[7],
    ]));
    let start = position + 8;
    let end = start + size;
    let next = end + (size & 1);
    if next > parent_end {
        return Err(invalid_container("chunk_out_of_bounds"));
    }
    Ok(Chunk {
        kind: [header[0], header[1], header[2], header[3]],
        start,
        end,
        next,
    })
}

/// 读取固定长度头部，EOF 归类为容器损坏，非 EOF 系统故障保留服务端 I/O 分类。
fn read_header<const N: usize>(reader: &mut impl Read) -> Result<[u8; N], ImageValidationError> {
    let mut bytes = [0_u8; N];
    reader.read_exact(&mut bytes).map_err(|error| {
        map_read_io_error(ImageFormat::Webp, "webp_read", "unexpected_eof", error)
    })?;
    Ok(bytes)
}

/// 读取 WebP 使用的小端 24 位无符号整数（调用方保证切片长度至少为 3）。
fn uint24(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16)
}

/// 构造 WebP 容器结构非法错误。
const fn invalid_container(reason: &'static str) -> ImageValidationError {
    ImageValidationError::InvalidContainer {
        format: ImageFormat::Webp,
        reason,
    }
}
