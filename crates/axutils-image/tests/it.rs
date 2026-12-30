//! `axutils-image` 单一集成测试入口。
//!
//! 使用纯代码合成的最小合法与恶意样本，覆盖所有图片格式的静态/动画解码、尾标记校验、
//! 容器与内嵌码流防炸弹加固、`ErrorMeta` 脱敏分类，以及 `ImageValidationPool` 并发与取消语义。

use std::{
    env,
    error::Error,
    fs::{self, File},
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    process,
    sync::atomic::{AtomicU64, Ordering},
};

#[cfg(any(feature = "jpeg", feature = "tiff", feature = "ico"))]
use std::iter::repeat_n;

use axutils_core::error::{ErrorCategory, ErrorMeta};
use axutils_image::{
    ImageFormat, ImageLimits, ImageValidationError, validate_image_file, validate_image_reader,
};

#[cfg(feature = "async")]
use axutils_image::ImageValidationPool;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 自动清理的临时测试文件，优先落盘在 Cargo 测试专用临时目录，避免宿主机环境目录权限差异。
struct TempFileGuard {
    path: PathBuf,
}

impl TempFileGuard {
    fn write_bytes(tag: &str, bytes: &[u8]) -> (Self, File) {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = process::id();
        let base_dir = option_env!("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(env::temp_dir);
        fs::create_dir_all(&base_dir).expect("create test temp dir");
        let path = base_dir.join(format!("axutils_image_it_{pid}_{seq}_{tag}.bin"));
        let mut file = File::options()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
            .expect("create temp test file");
        file.write_all(bytes).expect("write temp test file");
        file.flush().expect("flush temp test file");
        file.rewind().expect("rewind temp test file");
        (Self { path }, file)
    }

    #[cfg(any(feature = "jpeg", all(feature = "async", feature = "png")))]
    fn reopen_read(&self) -> File {
        File::open(&self.path).expect("reopen temp test file")
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// 模拟底层文件系统非 EOF 故障的读取器，验证服务端 I/O 错误分类与脱敏。
struct FailingReader {
    kind: io::ErrorKind,
    fail_after_bytes: usize,
    data: Vec<u8>,
    pos: usize,
}

impl Read for FailingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.fail_after_bytes {
            return Err(io::Error::new(
                self.kind,
                "sensitive /var/secret/token.key disk failure",
            ));
        }
        let avail = (self.fail_after_bytes - self.pos).min(self.data.len() - self.pos);
        let n = avail.min(buf.len());
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Seek for FailingReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let next = match pos {
            SeekFrom::Start(offset) => offset as i64,
            SeekFrom::End(offset) => self.data.len() as i64 + offset,
            SeekFrom::Current(offset) => self.pos as i64 + offset,
        };
        if next < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "negative seek"));
        }
        self.pos = next as usize;
        Ok(self.pos as u64)
    }
}

/// 所有受支持格式切片。
const ALL_FORMATS: &[ImageFormat] = &[
    ImageFormat::Jpeg,
    ImageFormat::Png,
    ImageFormat::Webp,
    ImageFormat::Gif,
    ImageFormat::Bmp,
    ImageFormat::Tiff,
    ImageFormat::Ico,
];

// ============================================================================
// 基础契约测试（--no-default-features 下同样运行）
// ============================================================================

#[test]
fn format_mime_types_and_limits_builders() {
    assert_eq!(ImageFormat::Jpeg.mime_type(), "image/jpeg");
    assert_eq!(ImageFormat::Png.mime_type(), "image/png");
    assert_eq!(ImageFormat::Webp.mime_type(), "image/webp");
    assert_eq!(ImageFormat::Gif.mime_type(), "image/gif");
    assert_eq!(ImageFormat::Bmp.mime_type(), "image/bmp");
    assert_eq!(ImageFormat::Tiff.mime_type(), "image/tiff");
    assert_eq!(ImageFormat::Ico.mime_type(), "image/x-icon");

    let defaults = ImageLimits::default();
    assert_eq!(defaults, ImageLimits::new());
    assert_eq!(defaults.max_side(), 4096);
    assert_eq!(defaults.max_pixels(), 16 * 1024 * 1024);
    assert_eq!(defaults.max_animated_pixels(), 4 * 1024 * 1024);
    assert_eq!(defaults.max_total_pixels(), 64 * 1024 * 1024);
    assert_eq!(defaults.max_frames(), 120);
    assert_eq!(defaults.max_alloc_bytes(), 64 * 1024 * 1024);
    assert_eq!(defaults.max_metadata_bytes(), 1024 * 1024);
    assert_eq!(defaults.max_jpeg_scans(), 100);
    assert!(defaults.require_strict_trailer());

    let custom = ImageLimits::new()
        .with_max_side(512)
        .unwrap()
        .with_max_pixels(100_000)
        .unwrap()
        .with_max_animated_pixels(50_000)
        .unwrap()
        .with_max_total_pixels(200_000)
        .unwrap()
        .with_max_frames(10)
        .unwrap()
        .with_max_alloc_bytes(1024 * 1024)
        .unwrap()
        .with_max_metadata_bytes(32 * 1024)
        .unwrap()
        .with_max_jpeg_scans(8)
        .unwrap()
        .with_require_strict_trailer(false);
    assert_eq!(custom.max_side(), 512);
    assert_eq!(custom.max_pixels(), 100_000);
    assert_eq!(custom.max_animated_pixels(), 50_000);
    assert_eq!(custom.max_total_pixels(), 200_000);
    assert_eq!(custom.max_frames(), 10);
    assert_eq!(custom.max_alloc_bytes(), 1024 * 1024);
    assert_eq!(custom.max_metadata_bytes(), 32 * 1024);
    assert_eq!(custom.max_jpeg_scans(), 8);
    assert!(!custom.require_strict_trailer());

    for invalid in [
        ImageLimits::new().with_max_side(0),
        ImageLimits::new().with_max_pixels(0),
        ImageLimits::new().with_max_animated_pixels(0),
        ImageLimits::new().with_max_total_pixels(0),
        ImageLimits::new().with_max_frames(0),
        ImageLimits::new().with_max_alloc_bytes(0),
        ImageLimits::new().with_max_metadata_bytes(0),
        ImageLimits::new().with_max_jpeg_scans(0),
    ] {
        let err = invalid.expect_err("zero limit must fail");
        assert!(!err.is_client_error());
        assert_eq!(err.category(), ErrorCategory::Config);
        assert_eq!(err.error_code(), "image_invalid_config");
        assert!(!err.is_retryable());
        assert!(err.source().is_none());
    }
}

#[test]
fn empty_unsupported_disallowed_and_io_error_classification() {
    let limits = ImageLimits::default();

    let empty = validate_image_reader(Cursor::new(b""), 0, ALL_FORMATS, &limits).unwrap_err();
    assert_eq!(empty, ImageValidationError::EmptyInput);
    assert!(empty.is_client_error());
    assert_eq!(empty.category(), ErrorCategory::InvalidInput);
    assert_eq!(empty.error_code(), "image_empty_input");
    assert!(empty.source().is_none());

    let unknown =
        validate_image_reader(Cursor::new(b"not an image"), 12, ALL_FORMATS, &limits).unwrap_err();
    assert_eq!(unknown, ImageValidationError::UnsupportedFormat);
    assert!(unknown.is_client_error());
    assert_eq!(unknown.category(), ErrorCategory::InvalidInput);
    assert_eq!(unknown.error_code(), "image_unsupported_format");

    let png_magic = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];
    let disallowed = validate_image_reader(
        Cursor::new(&png_magic),
        png_magic.len() as u64,
        &[ImageFormat::Jpeg],
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        disallowed,
        ImageValidationError::FormatNotAllowed {
            format: ImageFormat::Png
        }
    );
    assert!(disallowed.is_client_error());
    assert_eq!(disallowed.error_code(), "image_format_not_allowed");

    // 模拟非 EOF 底层磁盘 I/O 错误，确认归类为服务端错误且彻底脱敏。
    let reader = FailingReader {
        kind: io::ErrorKind::PermissionDenied,
        fail_after_bytes: 0,
        data: vec![0; 32],
        pos: 0,
    };
    let io_err = validate_image_reader(reader, 32, ALL_FORMATS, &limits).unwrap_err();
    assert!(!io_err.is_client_error());
    assert_eq!(io_err.category(), ErrorCategory::Auth);
    assert_eq!(io_err.error_code(), "image_io");
    assert!(!io_err.is_retryable());
    assert!(io_err.source().is_none());
    let display = io_err.to_string();
    let debug = format!("{io_err:?}");
    assert!(!display.contains("secret") && !display.contains("token.key"));
    assert!(!debug.contains("secret") && !debug.contains("token.key"));

    let retryable_reader = FailingReader {
        kind: io::ErrorKind::TimedOut,
        fail_after_bytes: 0,
        data: vec![0; 32],
        pos: 0,
    };
    let timeout_err =
        validate_image_reader(retryable_reader, 32, ALL_FORMATS, &limits).unwrap_err();
    assert!(!timeout_err.is_client_error());
    assert!(timeout_err.is_retryable());
    assert!(timeout_err.is_timeout());

    // 文件入口空文件测试
    let (_guard, file) = TempFileGuard::write_bytes("empty", b"");
    let file_err = validate_image_file(&file, ALL_FORMATS, &limits).unwrap_err();
    assert_eq!(file_err, ImageValidationError::EmptyInput);
    assert!(file_err.is_client_error());
}

#[test]
fn disabled_feature_reports_client_error_when_format_compiled_out() {
    let limits = ImageLimits::default();
    let samples: &[(ImageFormat, &[u8])] = &[
        (ImageFormat::Jpeg, &[0xff, 0xd8, 0xff, 0xe0]),
        (
            ImageFormat::Png,
            &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
        ),
        (ImageFormat::Webp, b"RIFF\x04\x00\x00\x00WEBP"),
        (ImageFormat::Gif, b"GIF89a\x01\x00"),
        (ImageFormat::Bmp, b"BM\x00\x00"),
        (ImageFormat::Tiff, b"II*\x00\x08\x00\x00\x00"),
        (ImageFormat::Ico, &[0, 0, 1, 0, 1, 0]),
    ];
    for &(format, bytes) in samples {
        if !format.is_enabled() {
            let err =
                validate_image_reader(Cursor::new(bytes), bytes.len() as u64, &[format], &limits)
                    .unwrap_err();
            assert_eq!(err, ImageValidationError::FormatFeatureDisabled { format });
            assert!(err.is_client_error());
            assert_eq!(err.category(), ErrorCategory::InvalidInput);
            assert_eq!(err.error_code(), "image_format_feature_disabled");
            assert!(err.source().is_none());
        }
    }
}

// ============================================================================
// 最小合法/恶意样本合成辅助（纯代码构造，无外部 fixture 文件）
// ============================================================================

/// 构造最小标准灰度 Baseline JPEG（或拆分出 `JPEGTables` + 图像分段供 JPEG-TIFF 复用）。
#[cfg(any(feature = "jpeg", feature = "tiff"))]
fn build_minimal_baseline_jpeg_parts(width: u16, height: u16) -> (Vec<u8>, Vec<u8>) {
    let mut tables = Vec::new();
    tables.extend_from_slice(&[0xff, 0xd8]); // SOI
    // DQT: table 0, 8-bit, all 1s
    tables.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]);
    tables.extend_from_slice(&[1_u8; 64]);
    // DHT DC table 0: single 1-bit code `0` -> symbol 0x00
    tables.extend_from_slice(&[0xff, 0xc4, 0x00, 0x14, 0x00]);
    tables.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]);
    // DHT AC table 0: single 1-bit code `0` -> symbol 0x00 (EOB)
    tables.extend_from_slice(&[0xff, 0xc4, 0x00, 0x14, 0x10]);
    tables.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]);
    tables.extend_from_slice(&[0xff, 0xd9]); // EOI

    let mut image = Vec::new();
    image.extend_from_slice(&[0xff, 0xd8]); // SOI
    // SOF0: 8-bit precision, height, width, 1 component (id=1, sampling=1x1, qt=0)
    image.extend_from_slice(&[0xff, 0xc0, 0x00, 0x0b, 0x08]);
    image.extend_from_slice(&height.to_be_bytes());
    image.extend_from_slice(&width.to_be_bytes());
    image.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
    // SOS: 1 component id=1, DC=0 AC=0, Ss=0, Se=63, AhAl=0
    image.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f, 0x00]);

    let mcu_cols = usize::from(width).div_ceil(8);
    let mcu_rows = usize::from(height).div_ceil(8);
    let total_zero_bits = mcu_cols * mcu_rows * 2;
    let full_zero_bytes = total_zero_bits / 8;
    let rem_zero_bits = total_zero_bits % 8;
    image.extend(repeat_n(0x00_u8, full_zero_bytes));
    if rem_zero_bits > 0 {
        let pad = (1_u8 << (8 - rem_zero_bits)) - 1;
        image.push(pad);
    }
    image.extend_from_slice(&[0xff, 0xd9]); // EOI
    (tables, image)
}

#[cfg(any(feature = "jpeg", feature = "tiff"))]
fn build_minimal_baseline_jpeg(width: u16, height: u16) -> Vec<u8> {
    let (tables, image) = build_minimal_baseline_jpeg_parts(width, height);
    let mut full = Vec::with_capacity(tables.len() + image.len() - 4);
    full.extend_from_slice(&tables[..tables.len() - 2]);
    full.extend_from_slice(&image[2..]);
    full
}

/// 构造包含指定扫描次数的最小合法渐进式 JPEG（SOF2），用于验证 `max_jpeg_scans` 限流。
#[cfg(feature = "jpeg")]
fn build_progressive_jpeg(width: u16, height: u16, num_scans: u8) -> Vec<u8> {
    assert!((2..=64).contains(&num_scans));
    let mut out = Vec::new();
    out.extend_from_slice(&[0xff, 0xd8]); // SOI
    out.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]);
    out.extend_from_slice(&[1_u8; 64]);
    // SOF2 (progressive)
    out.extend_from_slice(&[0xff, 0xc2, 0x00, 0x0b, 0x08]);
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
    // DC DHT 0 + AC DHT 0
    out.extend_from_slice(&[0xff, 0xc4, 0x00, 0x14, 0x00]);
    out.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]);
    out.extend_from_slice(&[0xff, 0xc4, 0x00, 0x14, 0x10]);
    out.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]);

    let mcu_count = usize::from(width).div_ceil(8) * usize::from(height).div_ceil(8);
    let push_zero_bits = |buf: &mut Vec<u8>, bits: usize| {
        buf.extend(repeat_n(0x00_u8, bits / 8));
        if !bits.is_multiple_of(8) {
            buf.push((1_u8 << (8 - (bits % 8))) - 1);
        }
    };

    // Scan 1: DC (Ss=0, Se=0)
    out.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00]);
    push_zero_bits(&mut out, mcu_count);

    // Scans 2..=num_scans: 逐频带 AC 扫描（每条扫描 1 个谱带，全 EOB）
    for band in 1..num_scans {
        out.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, band, band, 0x00]);
        push_zero_bits(&mut out, mcu_count);
    }

    out.extend_from_slice(&[0xff, 0xd9]); // EOI
    out
}

#[cfg(any(feature = "png", feature = "ico"))]
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[cfg(any(feature = "png", feature = "ico"))]
fn make_png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = Vec::with_capacity(12 + data.len());
    chunk.extend_from_slice(&(data.len() as u32).to_be_bytes());
    chunk.extend_from_slice(kind);
    chunk.extend_from_slice(data);
    let checksum = crc32(&chunk[4..]);
    chunk.extend_from_slice(&checksum.to_be_bytes());
    chunk
}

#[cfg(any(feature = "png", feature = "ico"))]
fn encode_rgba_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    use image::{ColorType, ImageEncoder, codecs::png::PngEncoder};

    let pixels = rgba.repeat((width * height) as usize);
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(&pixels, width, height, ColorType::Rgba8.into())
        .expect("encode png");
    out
}

/// 从两张同尺寸 PNG 提取 `IDAT` 拼装成合法的 2 帧 APNG（默认图亦参与帧序）。
#[cfg(any(feature = "png", feature = "ico"))]
fn build_apng(width: u32, height: u32, num_frames: u32) -> Vec<u8> {
    let base = encode_rgba_png(width, height, [20, 120, 220, 255]);
    // 解析 base 中的 IHDR 和 IDAT 块
    let mut pos = 8;
    let mut ihdr = Vec::new();
    let mut idat_payload = Vec::new();
    while pos < base.len() {
        let len = u32::from_be_bytes(base[pos..pos + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = base[pos + 4..pos + 8].try_into().unwrap();
        let data = &base[pos + 8..pos + 8 + len];
        if &kind == b"IHDR" {
            ihdr.extend_from_slice(data);
        } else if &kind == b"IDAT" {
            idat_payload.extend_from_slice(data);
        }
        pos += 12 + len;
    }

    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    out.extend_from_slice(&make_png_chunk(b"IHDR", &ihdr));

    let mut actl = Vec::new();
    actl.extend_from_slice(&num_frames.to_be_bytes());
    actl.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(&make_png_chunk(b"acTL", &actl));

    let make_fctl = |seq: u32| -> Vec<u8> {
        let mut data = Vec::with_capacity(26);
        data.extend_from_slice(&seq.to_be_bytes());
        data.extend_from_slice(&width.to_be_bytes());
        data.extend_from_slice(&height.to_be_bytes());
        data.extend_from_slice(&0_u32.to_be_bytes()); // x_offset
        data.extend_from_slice(&0_u32.to_be_bytes()); // y_offset
        data.extend_from_slice(&1_u16.to_be_bytes()); // delay_num
        data.extend_from_slice(&10_u16.to_be_bytes()); // delay_den
        data.push(0); // dispose_op
        data.push(0); // blend_op
        make_png_chunk(b"fcTL", &data)
    };

    // 帧 0 使用 IDAT
    out.extend_from_slice(&make_fctl(0));
    out.extend_from_slice(&make_png_chunk(b"IDAT", &idat_payload));

    // 后续帧使用 fcTL + fdAT
    let mut seq = 1_u32;
    for _ in 1..num_frames {
        out.extend_from_slice(&make_fctl(seq));
        seq += 1;
        let mut fdat = Vec::with_capacity(4 + idat_payload.len());
        fdat.extend_from_slice(&seq.to_be_bytes());
        fdat.extend_from_slice(&idat_payload);
        seq += 1;
        out.extend_from_slice(&make_png_chunk(b"fdAT", &fdat));
    }

    out.extend_from_slice(&make_png_chunk(b"IEND", &[]));
    out
}

#[cfg(feature = "webp")]
fn encode_lossless_webp(width: u32, height: u32) -> Vec<u8> {
    use image::{ColorType, ImageEncoder, codecs::webp::WebPEncoder};

    let pixels = [10_u8, 200, 150, 255].repeat((width * height) as usize);
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .write_image(&pixels, width, height, ColorType::Rgba8.into())
        .expect("encode lossless webp");
    out
}

#[cfg(feature = "webp")]
fn make_riff_chunk(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len() + (payload.len() & 1));
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() & 1 == 1 {
        out.push(0);
    }
    out
}

#[cfg(feature = "webp")]
fn wrap_webp_riff(chunks: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + chunks.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((4 + chunks.len()) as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(chunks);
    out
}

#[cfg(feature = "webp")]
fn encode_u24_le(value: u32) -> [u8; 3] {
    [
        (value & 0xff) as u8,
        ((value >> 8) & 0xff) as u8,
        ((value >> 16) & 0xff) as u8,
    ]
}

#[cfg(feature = "webp")]
fn extract_vp8l_chunk(webp_bytes: &[u8]) -> Vec<u8> {
    assert_eq!(&webp_bytes[12..16], b"VP8L");
    let size = u32::from_le_bytes(webp_bytes[16..20].try_into().unwrap()) as usize;
    let total = 8 + size + (size & 1);
    webp_bytes[12..12 + total].to_vec()
}

#[cfg(feature = "webp")]
fn build_animated_webp(
    canvas: (u32, u32),
    frame_offset: (u32, u32),
    frame_declared: (u32, u32),
    subchunks: &[u8],
    repeat_frames: usize,
) -> Vec<u8> {
    let mut vp8x_payload = [0_u8; 10];
    vp8x_payload[0] = 0x02; // animation flag
    vp8x_payload[4..7].copy_from_slice(&encode_u24_le(canvas.0 - 1));
    vp8x_payload[7..10].copy_from_slice(&encode_u24_le(canvas.1 - 1));

    let anim_payload = [0_u8; 6]; // bg_color(4) + loop_count(2)

    let mut anmf_payload = Vec::with_capacity(16 + subchunks.len());
    anmf_payload.extend_from_slice(&encode_u24_le(frame_offset.0 / 2));
    anmf_payload.extend_from_slice(&encode_u24_le(frame_offset.1 / 2));
    anmf_payload.extend_from_slice(&encode_u24_le(frame_declared.0 - 1));
    anmf_payload.extend_from_slice(&encode_u24_le(frame_declared.1 - 1));
    anmf_payload.extend_from_slice(&encode_u24_le(100)); // duration 100ms
    anmf_payload.push(0); // flags
    anmf_payload.extend_from_slice(subchunks);

    let mut body = Vec::new();
    body.extend_from_slice(&make_riff_chunk(b"VP8X", &vp8x_payload));
    body.extend_from_slice(&make_riff_chunk(b"ANIM", &anim_payload));
    let anmf = make_riff_chunk(b"ANMF", &anmf_payload);
    for _ in 0..repeat_frames {
        body.extend_from_slice(&anmf);
    }
    wrap_webp_riff(&body)
}

#[cfg(feature = "gif")]
fn encode_gif(width: u16, height: u16, num_frames: usize) -> Vec<u8> {
    use image::{Frame, Rgba, RgbaImage, codecs::gif::GifEncoder};

    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut out);
        for i in 0..num_frames {
            let mut img = RgbaImage::new(u32::from(width), u32::from(height));
            for pixel in img.pixels_mut() {
                *pixel = Rgba([(i * 40) as u8, 128, 200, 255]);
            }
            encoder.encode_frame(Frame::new(img)).expect("encode gif");
        }
    }
    out
}

#[cfg(feature = "bmp")]
fn encode_bmp(width: u32, height: u32) -> Vec<u8> {
    use image::{ColorType, ImageEncoder, codecs::bmp::BmpEncoder};

    let pixels = [255_u8, 64, 32].repeat((width * height) as usize);
    let mut out = Vec::new();
    BmpEncoder::new(&mut out)
        .write_image(&pixels, width, height, ColorType::Rgb8.into())
        .expect("encode bmp");
    out
}

/// 构造最小小端经典 TIFF（支持单页/多页无压缩灰度图）。
#[cfg(feature = "tiff")]
fn build_multipage_gray_tiff(pages: &[(u32, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42_u16.to_le_bytes());
    out.extend_from_slice(&8_u32.to_le_bytes()); // first IFD at offset 8

    for (idx, &(width, height)) in pages.iter().enumerate() {
        let strip_len = width * height;
        let ifd_start = out.len() as u32;
        let entry_count = 9_u16;
        let strip_offset = ifd_start + 2 + u32::from(entry_count) * 12 + 4;
        let next_ifd = if idx + 1 < pages.len() {
            strip_offset + strip_len
        } else {
            0
        };

        out.extend_from_slice(&entry_count.to_le_bytes());
        let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, value: u32| {
            buf.extend_from_slice(&tag.to_le_bytes());
            buf.extend_from_slice(&ty.to_le_bytes());
            buf.extend_from_slice(&count.to_le_bytes());
            buf.extend_from_slice(&value.to_le_bytes());
        };
        push_entry(&mut out, 256, 4, 1, width); // ImageWidth
        push_entry(&mut out, 257, 4, 1, height); // ImageLength
        push_entry(&mut out, 258, 3, 1, 8); // BitsPerSample
        push_entry(&mut out, 259, 3, 1, 1); // Compression = None
        push_entry(&mut out, 262, 3, 1, 1); // PhotometricInterpretation = BlackIsZero
        push_entry(&mut out, 273, 4, 1, strip_offset); // StripOffsets
        push_entry(&mut out, 277, 3, 1, 1); // SamplesPerPixel
        push_entry(&mut out, 278, 4, 1, height); // RowsPerStrip
        push_entry(&mut out, 279, 4, 1, strip_len); // StripByteCounts
        out.extend_from_slice(&next_ifd.to_le_bytes());
        out.extend(repeat_n(0x7f_u8, strip_len as usize));
    }
    out
}

/// 构造带 `JPEGTables`（Tag 347）的 JPEG 压缩（Compression = 7）经典 TIFF；
/// 可指定内嵌 JPEG 的实际编码宽高以制造“尺寸不一致”攻击样本。
#[cfg(feature = "tiff")]
fn build_jpeg_compressed_tiff(declared: (u32, u32), embedded_jpeg_dims: (u16, u16)) -> Vec<u8> {
    let (tables, strip) =
        build_minimal_baseline_jpeg_parts(embedded_jpeg_dims.0, embedded_jpeg_dims.1);
    let mut out = Vec::new();
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42_u16.to_le_bytes());
    out.extend_from_slice(&8_u32.to_le_bytes());

    let entry_count = 10_u16;
    let tables_offset = 8 + 2 + u32::from(entry_count) * 12 + 4;
    let strip_offset = tables_offset + tables.len() as u32;

    out.extend_from_slice(&entry_count.to_le_bytes());
    let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, value: u32| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&ty.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&value.to_le_bytes());
    };
    push_entry(&mut out, 256, 4, 1, declared.0); // ImageWidth
    push_entry(&mut out, 257, 4, 1, declared.1); // ImageLength
    push_entry(&mut out, 258, 3, 1, 8); // BitsPerSample
    push_entry(&mut out, 259, 3, 1, 7); // Compression = JPEG
    push_entry(&mut out, 262, 3, 1, 1); // BlackIsZero
    push_entry(&mut out, 273, 4, 1, strip_offset); // StripOffsets
    push_entry(&mut out, 277, 3, 1, 1); // SamplesPerPixel
    push_entry(&mut out, 278, 4, 1, declared.1); // RowsPerStrip
    push_entry(&mut out, 279, 4, 1, strip.len() as u32); // StripByteCounts
    push_entry(&mut out, 347, 7, tables.len() as u32, tables_offset); // JPEGTables (UNDEFINED)
    out.extend_from_slice(&0_u32.to_le_bytes()); // next IFD = 0

    out.extend_from_slice(&tables);
    out.extend_from_slice(&strip);
    out
}

/// 构造大端（`MM`）单页/多页无压缩灰度经典 TIFF，覆盖大端字节序、`RowsPerStrip` 哨兵截断与外部 `RATIONAL` 标签。
#[cfg(feature = "tiff")]
fn build_big_endian_gray_tiff(pages: &[(u32, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"MM");
    out.extend_from_slice(&42_u16.to_be_bytes());
    out.extend_from_slice(&8_u32.to_be_bytes());

    let push_be_long = |buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, value: u32| {
        buf.extend_from_slice(&tag.to_be_bytes());
        buf.extend_from_slice(&ty.to_be_bytes());
        buf.extend_from_slice(&count.to_be_bytes());
        buf.extend_from_slice(&value.to_be_bytes());
    };
    let push_be_short = |buf: &mut Vec<u8>, tag: u16, value: u16| {
        buf.extend_from_slice(&tag.to_be_bytes());
        buf.extend_from_slice(&3_u16.to_be_bytes()); // SHORT
        buf.extend_from_slice(&1_u32.to_be_bytes());
        // 大端 16 位内联值必须左对齐放在 4 字节值域的前 2 字节。
        buf.extend_from_slice(&value.to_be_bytes());
        buf.extend_from_slice(&[0_u8; 2]);
    };

    for (idx, &(width, height)) in pages.iter().enumerate() {
        let strip_len = width * height;
        let ifd_start = out.len() as u32;
        let entry_count = 10_u16;
        let xres_offset = ifd_start + 2 + u32::from(entry_count) * 12 + 4;
        let strip_offset = xres_offset + 8;
        let next_ifd = if idx + 1 < pages.len() {
            strip_offset + strip_len
        } else {
            0
        };

        out.extend_from_slice(&entry_count.to_be_bytes());
        push_be_long(&mut out, 256, 4, 1, width); // ImageWidth
        push_be_long(&mut out, 257, 4, 1, height); // ImageLength
        push_be_short(&mut out, 258, 8); // BitsPerSample
        push_be_short(&mut out, 259, 1); // Compression = None
        push_be_short(&mut out, 262, 1); // PhotometricInterpretation = BlackIsZero
        push_be_long(&mut out, 273, 4, 1, strip_offset); // StripOffsets
        push_be_short(&mut out, 277, 1); // SamplesPerPixel
        push_be_long(&mut out, 278, 4, 1, u32::MAX); // RowsPerStrip sentinel (> height)
        push_be_long(&mut out, 279, 4, 1, strip_len); // StripByteCounts
        push_be_long(&mut out, 282, 5, 1, xres_offset); // XResolution (RATIONAL, width = 8)
        out.extend_from_slice(&next_ifd.to_be_bytes());
        out.extend_from_slice(&72_u32.to_be_bytes());
        out.extend_from_slice(&1_u32.to_be_bytes());
        out.extend(repeat_n(0x5a_u8, strip_len as usize));
    }
    out
}

/// 构造单 Tile 无压缩小端灰度 TIFF。
#[cfg(feature = "tiff")]
fn build_tiled_gray_tiff(width: u32, height: u32, tile_w: u32, tile_h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42_u16.to_le_bytes());
    out.extend_from_slice(&8_u32.to_le_bytes());
    let entry_count = 10_u16;
    let tile_offset = 8 + 2 + u32::from(entry_count) * 12 + 4;
    let tile_len = tile_w * tile_h;
    out.extend_from_slice(&entry_count.to_le_bytes());
    let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, value: u32| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&ty.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&value.to_le_bytes());
    };
    push_entry(&mut out, 256, 4, 1, width);
    push_entry(&mut out, 257, 4, 1, height);
    push_entry(&mut out, 258, 3, 1, 8);
    push_entry(&mut out, 259, 3, 1, 1);
    push_entry(&mut out, 262, 3, 1, 1);
    push_entry(&mut out, 277, 3, 1, 1);
    push_entry(&mut out, 322, 4, 1, tile_w);
    push_entry(&mut out, 323, 4, 1, tile_h);
    push_entry(&mut out, 324, 4, 1, tile_offset);
    push_entry(&mut out, 325, 4, 1, tile_len);
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend(repeat_n(0x42_u8, tile_len as usize));
    out
}

/// 构造带 `JPEGTables` 的单 Tile JPEG 压缩经典 TIFF。
#[cfg(feature = "tiff")]
fn build_tiled_jpeg_tiff(width: u16, height: u16) -> Vec<u8> {
    let (tables, tile) = build_minimal_baseline_jpeg_parts(width, height);
    let mut out = Vec::new();
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42_u16.to_le_bytes());
    out.extend_from_slice(&8_u32.to_le_bytes());
    let entry_count = 11_u16;
    let tables_offset = 8 + 2 + u32::from(entry_count) * 12 + 4;
    let tile_offset = tables_offset + tables.len() as u32;
    out.extend_from_slice(&entry_count.to_le_bytes());
    let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, value: u32| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&ty.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&value.to_le_bytes());
    };
    push_entry(&mut out, 256, 4, 1, u32::from(width));
    push_entry(&mut out, 257, 4, 1, u32::from(height));
    push_entry(&mut out, 258, 3, 1, 8);
    push_entry(&mut out, 259, 3, 1, 7); // Compression = JPEG
    push_entry(&mut out, 262, 3, 1, 1);
    push_entry(&mut out, 277, 3, 1, 1);
    push_entry(&mut out, 322, 4, 1, u32::from(width));
    push_entry(&mut out, 323, 4, 1, u32::from(height));
    push_entry(&mut out, 324, 4, 1, tile_offset);
    push_entry(&mut out, 325, 4, 1, tile.len() as u32);
    push_entry(&mut out, 347, 7, tables.len() as u32, tables_offset);
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&tables);
    out.extend_from_slice(&tile);
    out
}

/// 构造不含 `JPEGTables` 标签、直接携带完整内嵌 JPEG 条带的 TIFF（可注入自定义条带字节）。
#[cfg(feature = "tiff")]
fn build_standalone_jpeg_tiff(width: u32, height: u32, strip_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42_u16.to_le_bytes());
    out.extend_from_slice(&8_u32.to_le_bytes());
    let entry_count = 9_u16;
    let strip_offset = 8 + 2 + u32::from(entry_count) * 12 + 4;
    out.extend_from_slice(&entry_count.to_le_bytes());
    let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, value: u32| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&ty.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&value.to_le_bytes());
    };
    push_entry(&mut out, 256, 4, 1, width);
    push_entry(&mut out, 257, 4, 1, height);
    push_entry(&mut out, 258, 3, 1, 8);
    push_entry(&mut out, 259, 3, 1, 7); // Compression = JPEG
    push_entry(&mut out, 262, 3, 1, 1);
    push_entry(&mut out, 273, 4, 1, strip_offset);
    push_entry(&mut out, 277, 3, 1, 1);
    push_entry(&mut out, 278, 4, 1, height);
    push_entry(&mut out, 279, 4, 1, strip_bytes.len() as u32);
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(strip_bytes);
    out
}

#[cfg(feature = "ico")]
fn build_png_ico(entries: &[(u8, u8, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    let mut offset = 6_u32 + (entries.len() as u32) * 16;
    for &(w, h, payload) in entries {
        out.extend_from_slice(&[w, h, 0, 0]);
        out.extend_from_slice(&1_u16.to_le_bytes()); // planes
        out.extend_from_slice(&32_u16.to_le_bytes()); // bpp
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += payload.len() as u32;
    }
    for &(_, _, payload) in entries {
        out.extend_from_slice(payload);
    }
    out
}

// ============================================================================
// JPEG 测试：正常图、截断/尾随、超扫描渐进 JPEG、尺寸超限
// ============================================================================

#[cfg(feature = "jpeg")]
#[test]
fn jpeg_valid_truncated_and_progressive_scan_limit() {
    let limits = ImageLimits::default();
    let valid = build_minimal_baseline_jpeg(16, 8);
    let info = validate_image_reader(
        Cursor::new(&valid),
        valid.len() as u64,
        &[ImageFormat::Jpeg],
        &limits,
    )
    .expect("valid baseline jpeg");
    assert_eq!(info.format, ImageFormat::Jpeg);
    assert_eq!(info.mime_type, "image/jpeg");
    assert_eq!((info.width, info.height), (16, 8));

    // 通过 validate_image_file 校验并确认原始文件字节未被修改
    let (guard, file) = TempFileGuard::write_bytes("valid_jpeg", &valid);
    let file_info = validate_image_file(&file, ALL_FORMATS, &limits).expect("valid jpeg file");
    assert_eq!(file_info, info);
    let mut after = Vec::new();
    guard.reopen_read().read_to_end(&mut after).unwrap();
    assert_eq!(after, valid);

    // 截断 EOI 尾标记被拒
    let truncated = &valid[..valid.len() - 2];
    let err = validate_image_reader(
        Cursor::new(truncated),
        truncated.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::TruncatedOrInvalidTrailer {
            format: ImageFormat::Jpeg
        }
    );
    assert!(err.is_client_error());

    // 尾部附带额外垃圾字节被拒
    let mut trailing = valid.clone();
    trailing.extend_from_slice(b"junk");
    let err = validate_image_reader(
        Cursor::new(&trailing),
        trailing.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::TruncatedOrInvalidTrailer {
            format: ImageFormat::Jpeg
        }
    );

    // 渐进式多扫描 JPEG：在限额内通过，超 max_jpeg_scans 被拒
    let prog = build_progressive_jpeg(8, 8, 6);
    let allow_scans = ImageLimits::new().with_max_jpeg_scans(10).unwrap();
    let prog_info = validate_image_reader(
        Cursor::new(&prog),
        prog.len() as u64,
        &[ImageFormat::Jpeg],
        &allow_scans,
    )
    .expect("progressive jpeg within scan limit");
    assert_eq!((prog_info.width, prog_info.height), (8, 8));

    let tight_scans = ImageLimits::new().with_max_jpeg_scans(3).unwrap();
    let err = validate_image_reader(
        Cursor::new(&prog),
        prog.len() as u64,
        &[ImageFormat::Jpeg],
        &tight_scans,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::DecodeFailed {
            format: ImageFormat::Jpeg
        }
    );
    assert!(err.is_client_error());
}

// ============================================================================
// PNG / APNG 测试：静态、动画、截断 IEND、帧数与累计像素超限
// ============================================================================

#[cfg(feature = "png")]
#[test]
fn png_static_apng_truncated_and_limits() {
    let limits = ImageLimits::default();
    let png = encode_rgba_png(12, 10, [10, 20, 30, 255]);
    let info = validate_image_reader(Cursor::new(&png), png.len() as u64, ALL_FORMATS, &limits)
        .expect("valid static png");
    assert_eq!(info.format, ImageFormat::Png);
    assert_eq!(info.mime_type, "image/png");
    assert_eq!((info.width, info.height), (12, 10));

    // 截断 IEND 被拒
    let truncated = &png[..png.len() - 4];
    let err = validate_image_reader(
        Cursor::new(truncated),
        truncated.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::TruncatedOrInvalidTrailer {
            format: ImageFormat::Png
        }
    );
    assert!(err.is_client_error());

    // 合法 3 帧 APNG 通过
    let apng = build_apng(8, 8, 3);
    let apng_info =
        validate_image_reader(Cursor::new(&apng), apng.len() as u64, ALL_FORMATS, &limits)
            .expect("valid apng");
    assert_eq!(apng_info.format, ImageFormat::Png);
    assert_eq!((apng_info.width, apng_info.height), (8, 8));

    // APNG 超 max_frames 被拒
    let tight_frames = ImageLimits::new().with_max_frames(2).unwrap();
    let err = validate_image_reader(
        Cursor::new(&apng),
        apng.len() as u64,
        ALL_FORMATS,
        &tight_frames,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::FrameLimitExceeded { max_frames: 2 }
    );
    assert!(err.is_client_error());

    // APNG 超 max_total_pixels 被拒（每帧 64 像素，3 帧共 192 > 150）
    let tight_total = ImageLimits::new().with_max_total_pixels(150).unwrap();
    let err = validate_image_reader(
        Cursor::new(&apng),
        apng.len() as u64,
        ALL_FORMATS,
        &tight_total,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::TotalPixelLimitExceeded {
            max_total_pixels: 150
        }
    );
    assert!(err.is_client_error());
}

// ============================================================================
// GIF & BMP 测试：静态/动画、截断 0x3B 尾标记、尺寸超限
// ============================================================================

#[cfg(feature = "gif")]
#[test]
fn gif_valid_animated_and_truncated_trailer() {
    let limits = ImageLimits::default();
    let gif = encode_gif(10, 6, 2);
    let info = validate_image_reader(Cursor::new(&gif), gif.len() as u64, ALL_FORMATS, &limits)
        .expect("valid animated gif");
    assert_eq!(info.format, ImageFormat::Gif);
    assert_eq!(info.mime_type, "image/gif");
    assert_eq!((info.width, info.height), (10, 6));

    // 截断 0x3B 尾标记被拒
    let truncated = &gif[..gif.len() - 1];
    let err = validate_image_reader(
        Cursor::new(truncated),
        truncated.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::TruncatedOrInvalidTrailer {
            format: ImageFormat::Gif
        }
    );
    assert!(err.is_client_error());

    // 动画画布超 max_animated_pixels 被拒
    let tight_canvas = ImageLimits::new().with_max_animated_pixels(30).unwrap();
    let err = validate_image_reader(
        Cursor::new(&gif),
        gif.len() as u64,
        ALL_FORMATS,
        &tight_canvas,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ImageValidationError::DimensionLimitExceeded { .. }
    ));
    assert!(err.is_client_error());
}

#[cfg(feature = "bmp")]
#[test]
fn bmp_valid_and_dimension_limit() {
    let limits = ImageLimits::default();
    let bmp = encode_bmp(9, 7);
    let info = validate_image_reader(Cursor::new(&bmp), bmp.len() as u64, ALL_FORMATS, &limits)
        .expect("valid bmp");
    assert_eq!(info.format, ImageFormat::Bmp);
    assert_eq!(info.mime_type, "image/bmp");
    assert_eq!((info.width, info.height), (9, 7));

    let tight_side = ImageLimits::new().with_max_side(8).unwrap();
    let err = validate_image_reader(
        Cursor::new(&bmp),
        bmp.len() as u64,
        ALL_FORMATS,
        &tight_side,
    )
    .unwrap_err();
    assert!(err.is_client_error());
}

// ============================================================================
// WebP 测试：静态/动画、小画布超大帧、ANMF 越界、ALPH 后未知块
// ============================================================================

#[cfg(feature = "webp")]
#[test]
fn webp_valid_and_container_hardening() {
    let limits = ImageLimits::default();

    // 静态无损 VP8L
    let static_webp = encode_lossless_webp(8, 6);
    let info = validate_image_reader(
        Cursor::new(&static_webp),
        static_webp.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .expect("valid static webp");
    assert_eq!(info.format, ImageFormat::Webp);
    assert_eq!(info.mime_type, "image/webp");
    assert_eq!((info.width, info.height), (8, 6));

    // 合法动画 WebP（2 帧）
    let vp8l_4x4 = extract_vp8l_chunk(&encode_lossless_webp(4, 4));
    let anim_webp = build_animated_webp((8, 8), (2, 2), (4, 4), &vp8l_4x4, 2);
    let anim_info = validate_image_reader(
        Cursor::new(&anim_webp),
        anim_webp.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .expect("valid animated webp");
    assert_eq!(anim_info.format, ImageFormat::Webp);
    assert_eq!((anim_info.width, anim_info.height), (8, 8));

    // 恶意 1：小画布（8x8）与小 ANMF 帧头（4x4）包裹超大 VP8 码流（2048x2048）
    let mut fake_huge_vp8 = [0_u8; 10];
    fake_huge_vp8[3..6].copy_from_slice(&[0x9d, 0x01, 0x2a]);
    fake_huge_vp8[6..8].copy_from_slice(&2048_u16.to_le_bytes());
    fake_huge_vp8[8..10].copy_from_slice(&2048_u16.to_le_bytes());
    let huge_vp8_chunk = make_riff_chunk(b"VP8 ", &fake_huge_vp8);
    let bomb_small_canvas = build_animated_webp((8, 8), (0, 0), (4, 4), &huge_vp8_chunk, 1);
    let err = validate_image_reader(
        Cursor::new(&bomb_small_canvas),
        bomb_small_canvas.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Webp,
            reason: "anmf_bitstream_mismatch"
        }
    );
    assert!(err.is_client_error());

    // 恶意 2：ANMF 帧越出画布右边界（offset_x=6 + width=4 > canvas=8）
    let oob_anmf = build_animated_webp((8, 8), (6, 0), (4, 4), &vp8l_4x4, 1);
    let err = validate_image_reader(
        Cursor::new(&oob_anmf),
        oob_anmf.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Webp,
            reason: "anmf_out_of_canvas"
        }
    );
    assert!(err.is_client_error());

    // 恶意 3：ANMF 内 ALPH 之后夹带未知块 JUNK
    let mut alph_junk_vp8 = Vec::new();
    alph_junk_vp8.extend_from_slice(&make_riff_chunk(b"ALPH", &[0, 0, 0, 0]));
    alph_junk_vp8.extend_from_slice(&make_riff_chunk(b"JUNK", &[1, 2, 3, 4]));
    let mut small_vp8 = [0_u8; 10];
    small_vp8[3..6].copy_from_slice(&[0x9d, 0x01, 0x2a]);
    small_vp8[6..8].copy_from_slice(&4_u16.to_le_bytes());
    small_vp8[8..10].copy_from_slice(&4_u16.to_le_bytes());
    alph_junk_vp8.extend_from_slice(&make_riff_chunk(b"VP8 ", &small_vp8));
    let evil_alph = build_animated_webp((8, 8), (0, 0), (4, 4), &alph_junk_vp8, 1);
    let err = validate_image_reader(
        Cursor::new(&evil_alph),
        evil_alph.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Webp,
            reason: "unexpected_anmf_subchunk"
        }
    );
    assert!(err.is_client_error());
}

// ============================================================================
// TIFF 测试：多页、JPEG+JPEGTables、IFD 成环、巨量 tag、超大 tile、内嵌 JPEG 尺寸不符
// ============================================================================

#[cfg(feature = "tiff")]
#[test]
fn tiff_valid_multipage_jpeg_and_bomb_defenses() {
    let limits = ImageLimits::default();

    // 1. 合法多页 TIFF（返回首页尺寸，但会完整校验全部页面）
    let multipage = build_multipage_gray_tiff(&[(12, 10), (6, 4)]);
    let info = validate_image_reader(
        Cursor::new(&multipage),
        multipage.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .expect("valid multipage tiff");
    assert_eq!(info.format, ImageFormat::Tiff);
    assert_eq!(info.mime_type, "image/tiff");
    assert_eq!((info.width, info.height), (12, 10));

    // 2. 合法 JPEG 压缩（带 JPEGTables）TIFF
    let valid_jpeg_tiff = build_jpeg_compressed_tiff((8, 8), (8, 8));
    let jpeg_tiff_info = validate_image_reader(
        Cursor::new(&valid_jpeg_tiff),
        valid_jpeg_tiff.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .expect("valid jpeg-compressed tiff");
    assert_eq!(jpeg_tiff_info.format, ImageFormat::Tiff);
    assert_eq!((jpeg_tiff_info.width, jpeg_tiff_info.height), (8, 8));

    // 3. 恶意 IFD 成环（IFD0 -> IFD0）
    let mut cyclic = build_multipage_gray_tiff(&[(4, 4)]);
    let next_ifd_pos = 8 + 2 + 9 * 12;
    cyclic[next_ifd_pos..next_ifd_pos + 4].copy_from_slice(&8_u32.to_le_bytes());
    let err = validate_image_reader(
        Cursor::new(&cyclic),
        cyclic.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Tiff,
            reason: "ifd_cycle"
        }
    );
    assert!(err.is_client_error());

    // 4. 恶意巨量 tag Value 展开炸弹（即使磁盘上单字节类型 count 很大也应被 max_metadata_bytes 拦截）
    let mut huge_tag = Vec::new();
    huge_tag.extend_from_slice(b"II");
    huge_tag.extend_from_slice(&42_u16.to_le_bytes());
    huge_tag.extend_from_slice(&8_u32.to_le_bytes());
    huge_tag.extend_from_slice(&1_u16.to_le_bytes()); // 1 entry
    huge_tag.extend_from_slice(&270_u16.to_le_bytes()); // ImageDescription
    huge_tag.extend_from_slice(&1_u16.to_le_bytes()); // BYTE (width 1)
    huge_tag.extend_from_slice(&100_000_u32.to_le_bytes()); // count = 100_000
    huge_tag.extend_from_slice(&26_u32.to_le_bytes()); // offset
    huge_tag.extend_from_slice(&0_u32.to_le_bytes()); // next IFD
    huge_tag.resize(26 + 100_000, 0);
    let tight_meta = ImageLimits::new()
        .with_max_metadata_bytes(64 * 1024)
        .unwrap();
    let err = validate_image_reader(
        Cursor::new(&huge_tag),
        huge_tag.len() as u64,
        ALL_FORMATS,
        &tight_meta,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ImageValidationError::AllocLimitExceeded { .. }
    ));
    assert!(err.is_client_error());

    // 5. 恶意超大 Tile（小逻辑画布 16x16，但 TileWidth=2048, TileLength=2048, SamplesPerPixel=4）
    let mut huge_tile = Vec::new();
    huge_tile.extend_from_slice(b"II");
    huge_tile.extend_from_slice(&42_u16.to_le_bytes());
    huge_tile.extend_from_slice(&8_u32.to_le_bytes());
    let entry_count = 10_u16;
    let payload_offset = 8 + 2 + u32::from(entry_count) * 12 + 4;
    huge_tile.extend_from_slice(&entry_count.to_le_bytes());
    let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, value: u32| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&ty.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&value.to_le_bytes());
    };
    push_entry(&mut huge_tile, 256, 4, 1, 16); // ImageWidth
    push_entry(&mut huge_tile, 257, 4, 1, 16); // ImageLength
    push_entry(&mut huge_tile, 258, 3, 1, 8); // BitsPerSample
    push_entry(&mut huge_tile, 259, 3, 1, 1); // Compression = None
    push_entry(&mut huge_tile, 262, 3, 1, 2); // RGB
    push_entry(&mut huge_tile, 277, 3, 1, 4); // SamplesPerPixel = 4
    push_entry(&mut huge_tile, 322, 4, 1, 2048); // TileWidth
    push_entry(&mut huge_tile, 323, 4, 1, 2048); // TileLength
    push_entry(&mut huge_tile, 324, 4, 1, payload_offset); // TileOffsets
    push_entry(&mut huge_tile, 325, 4, 1, 16); // TileByteCounts
    huge_tile.extend_from_slice(&0_u32.to_le_bytes());
    huge_tile.extend_from_slice(&[0_u8; 16]);

    let tight_alloc = ImageLimits::new()
        .with_max_alloc_bytes(1024 * 1024)
        .unwrap();
    let err = validate_image_reader(
        Cursor::new(&huge_tile),
        huge_tile.len() as u64,
        ALL_FORMATS,
        &tight_alloc,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ImageValidationError::AllocLimitExceeded { .. }
    ));
    assert!(err.is_client_error());

    // 6. 恶意内嵌 JPEG 尺寸与 TIFF 分块声明不一致（声明 8x8，实际内嵌 JPEG 16x16）
    let mismatched_jpeg_tiff = build_jpeg_compressed_tiff((8, 8), (16, 16));
    let err = validate_image_reader(
        Cursor::new(&mismatched_jpeg_tiff),
        mismatched_jpeg_tiff.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Tiff,
            reason: "embedded_jpeg_dimensions_mismatch"
        }
    );
    assert!(err.is_client_error());

    // 7. 恶意 JPEG-TIFF 多分块重叠引用放大（2 个 StripOffsets 指向同一内嵌 JPEG 字节区间）
    let (tables, strip) = build_minimal_baseline_jpeg_parts(8, 8);
    let mut overlap_tiff = Vec::new();
    overlap_tiff.extend_from_slice(b"II");
    overlap_tiff.extend_from_slice(&42_u16.to_le_bytes());
    overlap_tiff.extend_from_slice(&8_u32.to_le_bytes());
    let entry_count = 10_u16;
    let extra_start = 8 + 2 + u32::from(entry_count) * 12 + 4;
    let strip_offsets_offset = extra_start;
    let strip_counts_offset = strip_offsets_offset + 8;
    let tables_offset = strip_counts_offset + 8;
    let strip_offset = tables_offset + tables.len() as u32;
    overlap_tiff.extend_from_slice(&entry_count.to_le_bytes());
    push_entry(&mut overlap_tiff, 256, 4, 1, 8); // ImageWidth = 8
    push_entry(&mut overlap_tiff, 257, 4, 1, 16); // ImageLength = 16 (2 strips of 8 rows)
    push_entry(&mut overlap_tiff, 258, 3, 1, 8); // BitsPerSample = 8
    push_entry(&mut overlap_tiff, 259, 3, 1, 7); // Compression = JPEG
    push_entry(&mut overlap_tiff, 262, 3, 1, 1); // Photometric = BlackIsZero
    push_entry(&mut overlap_tiff, 273, 4, 2, strip_offsets_offset); // StripOffsets (2 overlapping)
    push_entry(&mut overlap_tiff, 277, 3, 1, 1); // SamplesPerPixel = 1
    push_entry(&mut overlap_tiff, 278, 4, 1, 8); // RowsPerStrip = 8
    push_entry(&mut overlap_tiff, 279, 4, 2, strip_counts_offset); // StripByteCounts
    push_entry(
        &mut overlap_tiff,
        347,
        7,
        tables.len() as u32,
        tables_offset,
    ); // JPEGTables
    overlap_tiff.extend_from_slice(&0_u32.to_le_bytes()); // next IFD
    overlap_tiff.extend_from_slice(&strip_offset.to_le_bytes());
    overlap_tiff.extend_from_slice(&strip_offset.to_le_bytes());
    overlap_tiff.extend_from_slice(&(strip.len() as u32).to_le_bytes());
    overlap_tiff.extend_from_slice(&(strip.len() as u32).to_le_bytes());
    overlap_tiff.extend_from_slice(&tables);
    overlap_tiff.extend_from_slice(&strip);
    let err = validate_image_reader(
        Cursor::new(&overlap_tiff),
        overlap_tiff.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Tiff,
            reason: "overlapping_jpeg_chunks"
        }
    );
    assert!(err.is_client_error());
}

#[cfg(feature = "tiff")]
#[test]
fn tiff_big_endian_tiled_and_standalone_jpeg_valid() {
    let limits = ImageLimits::default();

    // 1. 大端（MM）多页无压缩 TIFF，含 RowsPerStrip 哨兵与外部 RATIONAL 标签。
    let be_tiff = build_big_endian_gray_tiff(&[(10, 6), (4, 4)]);
    let info = validate_image_reader(
        Cursor::new(&be_tiff),
        be_tiff.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .expect("valid big-endian multipage tiff");
    assert_eq!(info.format, ImageFormat::Tiff);
    assert_eq!((info.width, info.height), (10, 6));

    // 2. 合法无压缩 Tile TIFF。
    let tiled = build_tiled_gray_tiff(16, 16, 16, 16);
    let tiled_info = validate_image_reader(
        Cursor::new(&tiled),
        tiled.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .expect("valid tiled tiff");
    assert_eq!((tiled_info.width, tiled_info.height), (16, 16));

    // 3. 合法 JPEG 压缩 Tile TIFF（覆盖 validate_jpeg_chunks 的 Tile 分支）。
    let tiled_jpeg = build_tiled_jpeg_tiff(16, 16);
    let tiled_jpeg_info = validate_image_reader(
        Cursor::new(&tiled_jpeg),
        tiled_jpeg.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .expect("valid tiled jpeg tiff");
    assert_eq!((tiled_jpeg_info.width, tiled_jpeg_info.height), (16, 16));

    // 4. 不含 JPEGTables 标签的独立 JPEG 条带 TIFF（覆盖 tables == None 分支）。
    let standalone_jpeg = build_minimal_baseline_jpeg(8, 8);
    let standalone_tiff = build_standalone_jpeg_tiff(8, 8, &standalone_jpeg);
    let standalone_info = validate_image_reader(
        Cursor::new(&standalone_tiff),
        standalone_tiff.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .expect("valid standalone jpeg tiff");
    assert_eq!((standalone_info.width, standalone_info.height), (8, 8));
}

#[cfg(feature = "tiff")]
#[test]
fn tiff_directory_header_and_metadata_edge_cases() {
    let limits = ImageLimits::default();
    let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, value: u32| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&ty.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&value.to_le_bytes());
    };

    // 1. 截断 TIFF 头（仅 6 字节，通过 4 字节魔数识别但在 8 字节头读取阶段 EOF）。
    let truncated_hdr = b"II*\x00\x08\x00";
    let err = validate_image_reader(
        Cursor::new(truncated_hdr),
        truncated_hdr.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Tiff,
            reason: "unexpected_eof",
        }
    );

    // 2. 空 IFD 链（首个 IFD 偏移为 0）。
    let empty_chain = b"II*\x00\x00\x00\x00\x00";
    let err = validate_image_reader(
        Cursor::new(empty_chain),
        empty_chain.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Tiff,
            reason: "empty_ifd_chain",
        }
    );

    // 3. 首页 IFD 偏移越界。
    let oob_ifd = b"II*\x00\xff\x00\x00\x00";
    let err = validate_image_reader(
        Cursor::new(oob_ifd),
        oob_ifd.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Tiff,
            reason: "range_out_of_bounds",
        }
    );

    // 4. IFD 条目声明超长导致截断越界。
    let mut trunc_ifd = Vec::new();
    trunc_ifd.extend_from_slice(b"II*\x00");
    trunc_ifd.extend_from_slice(&8_u32.to_le_bytes());
    trunc_ifd.extend_from_slice(&5_u16.to_le_bytes()); // 声称 5 项但仅给 12 字节
    trunc_ifd.extend_from_slice(&[0_u8; 12]);
    let err = validate_image_reader(
        Cursor::new(&trunc_ifd),
        trunc_ifd.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Tiff,
            reason: "range_out_of_bounds",
        }
    );

    // 5. 未知标签类型（type = 99）。
    let mut unknown_ty = Vec::new();
    unknown_ty.extend_from_slice(b"II*\x00");
    unknown_ty.extend_from_slice(&8_u32.to_le_bytes());
    unknown_ty.extend_from_slice(&1_u16.to_le_bytes());
    push_entry(&mut unknown_ty, 270, 99, 1, 0);
    unknown_ty.extend_from_slice(&0_u32.to_le_bytes());
    let err = validate_image_reader(
        Cursor::new(&unknown_ty),
        unknown_ty.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Tiff,
            reason: "unknown_tag_type",
        }
    );

    // 6. 外部标签偏移越界（LONG count = 4 需 16 字节，偏移指向文件外）。
    let mut oob_tag = Vec::new();
    oob_tag.extend_from_slice(b"II*\x00");
    oob_tag.extend_from_slice(&8_u32.to_le_bytes());
    oob_tag.extend_from_slice(&1_u16.to_le_bytes());
    push_entry(&mut oob_tag, 273, 4, 4, 9999);
    oob_tag.extend_from_slice(&0_u32.to_le_bytes());
    let err = validate_image_reader(
        Cursor::new(&oob_tag),
        oob_tag.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Tiff,
            reason: "range_out_of_bounds",
        }
    );

    // 7. 累计元数据展开预算超 max_alloc_bytes（单项未超 max_metadata_bytes）。
    let mut meta_over_alloc = Vec::new();
    meta_over_alloc.extend_from_slice(b"II*\x00");
    meta_over_alloc.extend_from_slice(&8_u32.to_le_bytes());
    meta_over_alloc.extend_from_slice(&1_u16.to_le_bytes());
    push_entry(&mut meta_over_alloc, 270, 1, 200, 26); // ImageDescription BYTE * 200
    meta_over_alloc.extend_from_slice(&0_u32.to_le_bytes());
    meta_over_alloc.resize(26 + 200, 0);
    let small_alloc_limits = ImageLimits::new()
        .with_max_metadata_bytes(1024 * 1024)
        .unwrap()
        .with_max_alloc_bytes(1024)
        .unwrap();
    let err = validate_image_reader(
        Cursor::new(&meta_over_alloc),
        meta_over_alloc.len() as u64,
        ALL_FORMATS,
        &small_alloc_limits,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ImageValidationError::AllocLimitExceeded {
            required: Some(_),
            limit: 1024
        }
    ));

    // 8. 非法 ImageWidth 标签类型（ASCII）。
    let mut bad_dim_tag = Vec::new();
    bad_dim_tag.extend_from_slice(b"II*\x00");
    bad_dim_tag.extend_from_slice(&8_u32.to_le_bytes());
    bad_dim_tag.extend_from_slice(&1_u16.to_le_bytes());
    push_entry(&mut bad_dim_tag, 256, 2, 1, 8);
    bad_dim_tag.extend_from_slice(&0_u32.to_le_bytes());
    let err = validate_image_reader(
        Cursor::new(&bad_dim_tag),
        bad_dim_tag.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Tiff,
            reason: "invalid_dimension_tag",
        }
    );

    // 9. 外部 8 字节 ImageWidth（LONG8）超过 u32::MAX，覆盖外部尺寸回读与溢出拦截。
    let mut huge_u64_dim = Vec::new();
    huge_u64_dim.extend_from_slice(b"II*\x00");
    huge_u64_dim.extend_from_slice(&8_u32.to_le_bytes());
    huge_u64_dim.extend_from_slice(&1_u16.to_le_bytes());
    push_entry(&mut huge_u64_dim, 256, 16, 1, 26); // LONG8 (width = 8) at offset 26
    huge_u64_dim.extend_from_slice(&0_u32.to_le_bytes());
    huge_u64_dim.extend_from_slice(&(u64::from(u32::MAX) + 1).to_le_bytes());
    let err = validate_image_reader(
        Cursor::new(&huge_u64_dim),
        huge_u64_dim.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ImageValidationError::DimensionLimitExceeded {
            width: u32::MAX,
            height: 1,
            ..
        }
    ));

    // 10. 多页超 max_frames 拦截。
    let three_pages = build_multipage_gray_tiff(&[(4, 4), (4, 4), (4, 4)]);
    let tight_frames = ImageLimits::new().with_max_frames(2).unwrap();
    let err = validate_image_reader(
        Cursor::new(&three_pages),
        three_pages.len() as u64,
        ALL_FORMATS,
        &tight_frames,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::FrameLimitExceeded { max_frames: 2 }
    );
}

#[cfg(feature = "tiff")]
#[test]
fn tiff_chunk_compression_limit_and_io_error_branches() {
    let limits = ImageLimits::default();
    let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, value: u32| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&ty.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&value.to_le_bytes());
    };

    // 1. 单页面积超 max_pixels（单边未超 max_side，绕过目录单边预检后由解码页尺寸检查拦截）。
    let page_12x10 = build_multipage_gray_tiff(&[(12, 10)]);
    let tight_pixels = ImageLimits::new()
        .with_max_side(16)
        .unwrap()
        .with_max_pixels(100)
        .unwrap();
    let err = validate_image_reader(
        Cursor::new(&page_12x10),
        page_12x10.len() as u64,
        ALL_FORMATS,
        &tight_pixels,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ImageValidationError::DimensionLimitExceeded {
            width: 12,
            height: 10,
            ..
        }
    ));

    // 2. 多页累计像素超 max_total_pixels。
    let two_10x10 = build_multipage_gray_tiff(&[(10, 10), (10, 10)]);
    let tight_total = ImageLimits::new()
        .with_max_pixels(120)
        .unwrap()
        .with_max_total_pixels(150)
        .unwrap();
    let err = validate_image_reader(
        Cursor::new(&two_10x10),
        two_10x10.len() as u64,
        ALL_FORMATS,
        &tight_total,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::TotalPixelLimitExceeded {
            max_total_pixels: 150
        }
    );

    // 3. 分块预算通过但整图输出缓冲超 max_alloc_bytes（64x64 分 4 条带，每条带 1024B <= 2048B < 4096B）。
    let mut multi_strip = Vec::new();
    multi_strip.extend_from_slice(b"II*\x00");
    multi_strip.extend_from_slice(&8_u32.to_le_bytes());
    let entry_count = 9_u16;
    let strip_offsets_pos = 8 + 2 + u32::from(entry_count) * 12 + 4;
    let strip_counts_pos = strip_offsets_pos + 16;
    let data_start = strip_counts_pos + 16;
    multi_strip.extend_from_slice(&entry_count.to_le_bytes());
    push_entry(&mut multi_strip, 256, 4, 1, 64);
    push_entry(&mut multi_strip, 257, 4, 1, 64);
    push_entry(&mut multi_strip, 258, 3, 1, 8);
    push_entry(&mut multi_strip, 259, 3, 1, 1);
    push_entry(&mut multi_strip, 262, 3, 1, 1);
    push_entry(&mut multi_strip, 273, 4, 4, strip_offsets_pos);
    push_entry(&mut multi_strip, 277, 3, 1, 1);
    push_entry(&mut multi_strip, 278, 4, 1, 16);
    push_entry(&mut multi_strip, 279, 4, 4, strip_counts_pos);
    multi_strip.extend_from_slice(&0_u32.to_le_bytes());
    for i in 0..4_u32 {
        multi_strip.extend_from_slice(&(data_start + i * 1024).to_le_bytes());
    }
    for _ in 0..4 {
        multi_strip.extend_from_slice(&1024_u32.to_le_bytes());
    }
    multi_strip.extend(repeat_n(0x33_u8, 4096));
    let tight_full_alloc = ImageLimits::new().with_max_alloc_bytes(2048).unwrap();
    let err = validate_image_reader(
        Cursor::new(&multi_strip),
        multi_strip.len() as u64,
        ALL_FORMATS,
        &tight_full_alloc,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::AllocLimitExceeded {
            required: Some(4096),
            limit: 2048
        }
    );

    // 4. Tile 尺寸本身超过 max_side（逻辑画布 16x16 合法，Tile 64x64 超 max_side = 32）。
    let oversize_tile = build_tiled_gray_tiff(16, 16, 64, 64);
    let tight_side = ImageLimits::new().with_max_side(32).unwrap();
    let err = validate_image_reader(
        Cursor::new(&oversize_tile),
        oversize_tile.len() as u64,
        ALL_FORMATS,
        &tight_side,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ImageValidationError::DimensionLimitExceeded {
            width: 64,
            height: 64,
            ..
        }
    ));

    // 5. 缺失必填标签（仅含 ImageWidth/ImageLength，缺失 StripOffsets 等）。
    let mut missing_tags = Vec::new();
    missing_tags.extend_from_slice(b"II*\x00");
    missing_tags.extend_from_slice(&8_u32.to_le_bytes());
    missing_tags.extend_from_slice(&2_u16.to_le_bytes());
    push_entry(&mut missing_tags, 256, 4, 1, 8);
    push_entry(&mut missing_tags, 257, 4, 1, 8);
    missing_tags.extend_from_slice(&0_u32.to_le_bytes());
    let err = validate_image_reader(
        Cursor::new(&missing_tags),
        missing_tags.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::DecodeFailed {
            format: ImageFormat::Tiff
        }
    );

    // 6. 非 JPEG 异常压缩算法（Compression = 99）。
    let mut bad_comp = build_multipage_gray_tiff(&[(8, 8)]);
    // 第 4 个条目（索引 3）为 Compression(259)，值域在偏移 8 + 2 + 3*12 + 8 = 54。
    bad_comp[54..58].copy_from_slice(&99_u32.to_le_bytes());
    let err = validate_image_reader(
        Cursor::new(&bad_comp),
        bad_comp.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::DecodeFailed {
            format: ImageFormat::Tiff
        }
    );

    // 7. 无压缩条带载荷截断（read_image_bytes 遇到 UnexpectedEof 映射为 DecodeFailed）。
    let full_16x16 = build_multipage_gray_tiff(&[(16, 16)]);
    let truncated_strip = &full_16x16[..full_16x16.len() - 64];
    let err = validate_image_reader(
        Cursor::new(truncated_strip),
        truncated_strip.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::DecodeFailed {
            format: ImageFormat::Tiff
        }
    );

    // 8. JPEG-TIFF 中 JPEGTables 存在但条带载荷过短（< 2 字节）。
    let mut short_tables = Vec::new();
    short_tables.extend_from_slice(b"II*\x00");
    short_tables.extend_from_slice(&8_u32.to_le_bytes());
    let entry_count = 10_u16;
    let tables_offset = 8 + 2 + u32::from(entry_count) * 12 + 4;
    let tiny_strip_offset = tables_offset + 4;
    short_tables.extend_from_slice(&entry_count.to_le_bytes());
    push_entry(&mut short_tables, 256, 4, 1, 8);
    push_entry(&mut short_tables, 257, 4, 1, 8);
    push_entry(&mut short_tables, 258, 3, 1, 8);
    push_entry(&mut short_tables, 259, 3, 1, 7);
    push_entry(&mut short_tables, 262, 3, 1, 1);
    push_entry(&mut short_tables, 273, 4, 1, tiny_strip_offset);
    push_entry(&mut short_tables, 277, 3, 1, 1);
    push_entry(&mut short_tables, 278, 4, 1, 8);
    push_entry(&mut short_tables, 279, 4, 1, 1);
    push_entry(&mut short_tables, 347, 7, 4, tables_offset);
    short_tables.extend_from_slice(&0_u32.to_le_bytes());
    short_tables.extend_from_slice(&[0xff, 0xd8, 0xff, 0xd9]);
    short_tables.push(0xff);
    let err = validate_image_reader(
        Cursor::new(&short_tables),
        short_tables.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Tiff,
            reason: "invalid_jpeg_tables",
        }
    );

    // 9. JPEG-TIFF 条带偏移越界与损坏内嵌 JPEG 头。
    let corrupt_jpeg_tiff = build_standalone_jpeg_tiff(8, 8, &[0xff, 0xd8, 0x00, 0x00, 0xff, 0xd9]);
    let err = validate_image_reader(
        Cursor::new(&corrupt_jpeg_tiff),
        corrupt_jpeg_tiff.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::DecodeFailed {
            format: ImageFormat::Tiff
        }
    );

    let oob_jpeg_tiff = build_standalone_jpeg_tiff(8, 8, &[0xff, 0xd8, 0xff, 0xd9]);
    let truncated_oob_jpeg = &oob_jpeg_tiff[..oob_jpeg_tiff.len() - 2];
    let err = validate_image_reader(
        Cursor::new(truncated_oob_jpeg),
        truncated_oob_jpeg.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Tiff,
            reason: "range_out_of_bounds",
        }
    );

    // 10. JPEG-TIFF 累计分块字节超 max_alloc_bytes（独立 JPEG 填充 COM 注释超 1024B，像素仅 64B）。
    let base_jpeg = build_minimal_baseline_jpeg(8, 8);
    let mut padded_jpeg = Vec::with_capacity(base_jpeg.len() + 1504);
    padded_jpeg.extend_from_slice(&base_jpeg[..2]); // SOI
    padded_jpeg.extend_from_slice(&[0xff, 0xfe]); // COM marker
    padded_jpeg.extend_from_slice(&1502_u16.to_be_bytes());
    padded_jpeg.extend(repeat_n(b'A', 1500));
    padded_jpeg.extend_from_slice(&base_jpeg[2..]);
    let padded_jpeg_tiff = build_standalone_jpeg_tiff(8, 8, &padded_jpeg);
    let tight_jpeg_alloc = ImageLimits::new().with_max_alloc_bytes(1024).unwrap();
    let err = validate_image_reader(
        Cursor::new(&padded_jpeg_tiff),
        padded_jpeg_tiff.len() as u64,
        ALL_FORMATS,
        &tight_jpeg_alloc,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ImageValidationError::AllocLimitExceeded {
            required: Some(_),
            limit: 1024
        }
    ));

    // 11. JPEG-TIFF StripOffsets 与 StripByteCounts 数量不匹配。
    let mut mismatch_table = Vec::new();
    mismatch_table.extend_from_slice(b"II*\x00");
    mismatch_table.extend_from_slice(&8_u32.to_le_bytes());
    let entry_count = 9_u16;
    let offsets_pos = 8 + 2 + u32::from(entry_count) * 12 + 4;
    let strip_pos = offsets_pos + 8;
    mismatch_table.extend_from_slice(&entry_count.to_le_bytes());
    push_entry(&mut mismatch_table, 256, 4, 1, 8);
    push_entry(&mut mismatch_table, 257, 4, 1, 16);
    push_entry(&mut mismatch_table, 258, 3, 1, 8);
    push_entry(&mut mismatch_table, 259, 3, 1, 7);
    push_entry(&mut mismatch_table, 262, 3, 1, 1);
    push_entry(&mut mismatch_table, 273, 4, 2, offsets_pos); // 2 offsets
    push_entry(&mut mismatch_table, 277, 3, 1, 1);
    push_entry(&mut mismatch_table, 278, 4, 1, 8);
    push_entry(&mut mismatch_table, 279, 4, 1, base_jpeg.len() as u32); // 1 byte count
    mismatch_table.extend_from_slice(&0_u32.to_le_bytes());
    mismatch_table.extend_from_slice(&strip_pos.to_le_bytes());
    mismatch_table.extend_from_slice(&strip_pos.to_le_bytes());
    mismatch_table.extend_from_slice(&base_jpeg);
    let err = validate_image_reader(
        Cursor::new(&mismatch_table),
        mismatch_table.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Tiff,
            reason: "jpeg_chunk_table_mismatch",
        } | ImageValidationError::DecodeFailed {
            format: ImageFormat::Tiff
        }
    ));
    assert!(err.is_client_error());

    // 12. 底层非 EOF I/O 错误分别命中目录预检（read_error）与像素解码（map_tiff_error）。
    let dir_io_reader = FailingReader {
        kind: io::ErrorKind::PermissionDenied,
        fail_after_bytes: 12,
        data: full_16x16.clone(),
        pos: 0,
    };
    let dir_io_err =
        validate_image_reader(dir_io_reader, full_16x16.len() as u64, ALL_FORMATS, &limits)
            .unwrap_err();
    assert_eq!(
        dir_io_err,
        ImageValidationError::Io {
            operation: "tiff_read",
            kind: io::ErrorKind::PermissionDenied,
        }
    );
    assert!(!dir_io_err.is_client_error());

    let decode_io_reader = FailingReader {
        kind: io::ErrorKind::PermissionDenied,
        fail_after_bytes: 200,
        data: full_16x16.clone(),
        pos: 0,
    };
    let decode_io_err = validate_image_reader(
        decode_io_reader,
        full_16x16.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        decode_io_err,
        ImageValidationError::Io {
            operation: "tiff_decode_read",
            kind: io::ErrorKind::PermissionDenied,
        }
    );
    assert!(!decode_io_err.is_client_error());
}

// ============================================================================
// ICO 测试：多子图、BMP 子图、重叠放大拒绝、PNG 尺寸不符拒绝、APNG 子图拒绝
// ============================================================================

#[cfg(feature = "ico")]
#[test]
fn ico_valid_multi_entry_and_defenses() {
    use image::{ColorType, ImageEncoder, codecs::ico::IcoEncoder};

    let limits = ImageLimits::default();

    // 1. 标准 BMP-DIB 单子图 ICO
    let mut bmp_ico = Vec::new();
    let pixels = [255_u8, 0, 128, 255].repeat(16 * 16);
    IcoEncoder::new(&mut bmp_ico)
        .write_image(&pixels, 16, 16, ColorType::Rgba8.into())
        .expect("encode bmp ico");
    let bmp_info = validate_image_reader(
        Cursor::new(&bmp_ico),
        bmp_ico.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .expect("valid bmp ico");
    assert_eq!(bmp_info.format, ImageFormat::Ico);
    assert_eq!(bmp_info.mime_type, "image/x-icon");
    assert_eq!((bmp_info.width, bmp_info.height), (16, 16));

    // 2. 多子图 PNG ICO（返回面积最大项 32x32）
    let png16 = encode_rgba_png(16, 16, [1, 2, 3, 255]);
    let png32 = encode_rgba_png(32, 32, [4, 5, 6, 255]);
    let multi_ico = build_png_ico(&[(16, 16, &png16), (32, 32, &png32)]);
    let multi_info = validate_image_reader(
        Cursor::new(&multi_ico),
        multi_ico.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .expect("valid multi-entry ico");
    assert_eq!((multi_info.width, multi_info.height), (32, 32));

    // 3. 恶意子图重叠引用放大（两条目录项指向同一载荷，即使加尾部填充也应被区间重叠检测拦截）
    let mut overlapping = Vec::new();
    overlapping.extend_from_slice(&[0, 0, 1, 0, 2, 0]);
    let shared_offset = (6 + 2 * 16) as u32;
    for _ in 0..2 {
        overlapping.extend_from_slice(&[16, 16, 0, 0]);
        overlapping.extend_from_slice(&1_u16.to_le_bytes());
        overlapping.extend_from_slice(&32_u16.to_le_bytes());
        overlapping.extend_from_slice(&(png16.len() as u32).to_le_bytes());
        overlapping.extend_from_slice(&shared_offset.to_le_bytes());
    }
    overlapping.extend_from_slice(&png16);
    overlapping.extend(repeat_n(0_u8, png16.len() + 64));
    let err = validate_image_reader(
        Cursor::new(&overlapping),
        overlapping.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Ico,
            reason: "overlapping_entry_data"
        }
    );
    assert!(err.is_client_error());

    // 4. 恶意 PNG 子图尺寸与目录声明不符（目录写 16x16，实际 PNG 为 32x32）
    let mismatch_ico = build_png_ico(&[(16, 16, &png32)]);
    let err = validate_image_reader(
        Cursor::new(&mismatch_ico),
        mismatch_ico.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Ico,
            reason: "png_entry_dimensions_mismatch"
        }
    );
    assert!(err.is_client_error());

    // 5. 恶意 APNG 子图拒绝
    let apng16 = build_apng(16, 16, 2);
    let apng_ico = build_png_ico(&[(16, 16, &apng16)]);
    let err = validate_image_reader(
        Cursor::new(&apng_ico),
        apng_ico.len() as u64,
        ALL_FORMATS,
        &limits,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidContainer {
            format: ImageFormat::Ico,
            reason: "apng_entry_unsupported"
        }
    );
    assert!(err.is_client_error());
}

// ============================================================================
// ImageValidationPool 异步并发控制、非法配置、无 Runtime 与取消释放许可测试
// ============================================================================

#[cfg(feature = "async")]
#[test]
fn pool_invalid_config_and_runtime_required() {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    let err = ImageValidationPool::new(0).unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::InvalidConfig {
            field: "max_concurrency"
        }
    );
    assert!(!err.is_client_error());
    assert_eq!(err.category(), ErrorCategory::Config);

    // 在无 Tokio runtime 的裸轮询上下文中调用 validate_file 应确定性返回 RuntimeRequired
    let pool = ImageValidationPool::new(2).unwrap();
    assert_eq!(pool.max_concurrency(), 2);
    assert_eq!(pool.available_permits(), 2);
    assert!(format!("{pool:?}").contains("ImageValidationPool"));

    let (_guard, file) = TempFileGuard::write_bytes("no_rt", b"hello");
    let mut fut = pin!(pool.validate_file(file, ALL_FORMATS.to_vec(), ImageLimits::default()));
    let mut cx = Context::from_waker(Waker::noop());
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(Err(err)) => {
            assert_eq!(err, ImageValidationError::RuntimeRequired);
            assert!(!err.is_client_error());
            assert_eq!(err.category(), ErrorCategory::Config);
            assert_eq!(err.error_code(), "image_runtime_required");
        }
        other => panic!("expected Ready(Err(RuntimeRequired)), got {other:?}"),
    }
    assert_eq!(pool.available_permits(), 2);
}

#[cfg(all(feature = "async", feature = "png"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool_concurrency_limit_and_cancel_releases_permits() {
    use std::time::Duration;
    use tokio::{
        spawn,
        time::{Instant, sleep, timeout},
    };

    let png = encode_rgba_png(64, 64, [100, 150, 200, 255]);
    let (guard, _file) = TempFileGuard::write_bytes("pool_png", &png);

    // 1. 有界并发池多任务并行校验，所有任务完成后许可完整归还
    let pool = ImageValidationPool::new(2).unwrap();
    let mut handles = Vec::new();
    for _ in 0..6 {
        let p = pool.clone();
        let f = guard.reopen_read();
        handles.push(spawn(async move {
            p.validate_file(f, vec![ImageFormat::Png], ImageLimits::default())
                .await
        }));
    }
    for handle in handles {
        let info = handle.await.unwrap().expect("pooled validation ok");
        assert_eq!(info.format, ImageFormat::Png);
        assert_eq!((info.width, info.height), (64, 64));
    }
    assert_eq!(pool.available_permits(), 2);

    // 2. 单许可池下并发发起多个任务并主动取消部分任务（覆盖排队取消与执行中 drop），
    //    验证不会泄露许可且后续校验恢复正常。
    let single_pool = ImageValidationPool::new(1).unwrap();
    let large_png = encode_rgba_png(512, 512, [42, 84, 126, 255]);
    let (large_guard, _large_file) = TempFileGuard::write_bytes("pool_large_png", &large_png);

    let p1 = single_pool.clone();
    let f1 = large_guard.reopen_read();
    let t1 = spawn(async move {
        p1.validate_file(f1, vec![ImageFormat::Png], ImageLimits::default())
            .await
    });

    // 第二个任务立即超时/取消（排队或运行中被 drop）
    let p2 = single_pool.clone();
    let f2 = large_guard.reopen_read();
    let cancel_result = timeout(
        Duration::from_nanos(1),
        p2.validate_file(f2, vec![ImageFormat::Png], ImageLimits::default()),
    )
    .await;
    // 无论超时取消还是极快完成，都必须确保许可最终全部释放。
    let _ = cancel_result;
    let info1 = t1.await.unwrap().expect("first task completes");
    assert_eq!((info1.width, info1.height), (512, 512));

    // 等待任何可能已在后台启动的阻塞任务自然收尾并归还许可
    let deadline = Instant::now() + Duration::from_secs(5);
    while single_pool.available_permits() != 1 && Instant::now() < deadline {
        sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(single_pool.available_permits(), 1);

    // 确认池仍可正常接纳并完成新任务
    let info_after = single_pool
        .validate_file(
            guard.reopen_read(),
            vec![ImageFormat::Png],
            ImageLimits::default(),
        )
        .await
        .expect("pool remains usable after cancellation");
    assert_eq!((info_after.width, info_after.height), (64, 64));
    assert_eq!(single_pool.available_permits(), 1);
}

#[test]
fn v410_format_extensions_enabled_formats_and_zero_decode_magic_sniff() {
    use axutils_image::{detect_image_format, detect_image_format_bytes};

    assert_eq!(ImageFormat::Jpeg.extension(), "jpg");
    assert_eq!(ImageFormat::Png.extension(), "png");
    assert_eq!(ImageFormat::Webp.extension(), "webp");
    assert_eq!(ImageFormat::Gif.extension(), "gif");
    assert_eq!(ImageFormat::Bmp.extension(), "bmp");
    assert_eq!(ImageFormat::Tiff.extension(), "tif");
    assert_eq!(ImageFormat::Ico.extension(), "ico");

    assert_eq!(ImageFormat::from_extension("jpg"), Some(ImageFormat::Jpeg));
    assert_eq!(
        ImageFormat::from_extension(".JPEG"),
        Some(ImageFormat::Jpeg)
    );
    assert_eq!(ImageFormat::from_extension(".PnG"), Some(ImageFormat::Png));
    assert_eq!(ImageFormat::from_extension("TIFF"), Some(ImageFormat::Tiff));
    assert_eq!(ImageFormat::from_extension("webp"), Some(ImageFormat::Webp));
    assert_eq!(ImageFormat::from_extension("gif"), Some(ImageFormat::Gif));
    assert_eq!(ImageFormat::from_extension("bmp"), Some(ImageFormat::Bmp));
    assert_eq!(ImageFormat::from_extension("ico"), Some(ImageFormat::Ico));
    assert_eq!(ImageFormat::from_extension("svg"), None);
    assert_eq!(ImageFormat::from_extension(""), None);

    let enabled = ImageFormat::enabled_formats();
    for fmt in ALL_FORMATS {
        assert_eq!(enabled.contains(fmt), fmt.is_enabled());
    }

    assert_eq!(
        detect_image_format_bytes(b""),
        Err(ImageValidationError::EmptyInput)
    );
    assert_eq!(
        detect_image_format_bytes(b"not-an-image"),
        Err(ImageValidationError::UnsupportedFormat)
    );
    assert_eq!(
        detect_image_format_bytes(&[0xff, 0xd8, 0xff, 0xe0]),
        Ok(ImageFormat::Jpeg)
    );
    assert_eq!(
        detect_image_format_bytes(b"RIFF\x00\x00\x00\x00WEBP"),
        Ok(ImageFormat::Webp)
    );
    assert_eq!(detect_image_format_bytes(b"GIF89a"), Ok(ImageFormat::Gif));
    assert_eq!(
        detect_image_format_bytes(b"BM\x00\x00"),
        Ok(ImageFormat::Bmp)
    );
    assert_eq!(detect_image_format_bytes(b"II*\x00"), Ok(ImageFormat::Tiff));
    assert_eq!(
        detect_image_format_bytes(&[0x00, 0x00, 0x01, 0x00]),
        Ok(ImageFormat::Ico)
    );
    let mut png_cursor = Cursor::new([0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    assert_eq!(detect_image_format(&mut png_cursor), Ok(ImageFormat::Png));
    let mut empty_cursor = Cursor::new(b"" as &[u8]);
    assert_eq!(
        detect_image_format(&mut empty_cursor),
        Err(ImageValidationError::EmptyInput)
    );

    // 覆盖 ImageValidationError 全部变体的 Display / ErrorMeta / is_client_error / source 脱敏契约。
    let err_cases = [
        (
            ImageValidationError::EmptyInput,
            true,
            ErrorCategory::InvalidInput,
            false,
        ),
        (
            ImageValidationError::UnsupportedFormat,
            true,
            ErrorCategory::InvalidInput,
            false,
        ),
        (
            ImageValidationError::FormatNotAllowed {
                format: ImageFormat::Png,
            },
            true,
            ErrorCategory::InvalidInput,
            false,
        ),
        (
            ImageValidationError::FormatFeatureDisabled {
                format: ImageFormat::Webp,
            },
            true,
            ErrorCategory::InvalidInput,
            false,
        ),
        (
            ImageValidationError::TruncatedOrInvalidTrailer {
                format: ImageFormat::Gif,
            },
            true,
            ErrorCategory::Codec,
            false,
        ),
        (
            ImageValidationError::DimensionLimitExceeded {
                width: 5000,
                height: 5000,
                max_side: 4096,
                max_pixels: 16_000_000,
            },
            true,
            ErrorCategory::InvalidInput,
            false,
        ),
        (
            ImageValidationError::FrameLimitExceeded { max_frames: 10 },
            true,
            ErrorCategory::InvalidInput,
            false,
        ),
        (
            ImageValidationError::TotalPixelLimitExceeded {
                max_total_pixels: 1000,
            },
            true,
            ErrorCategory::InvalidInput,
            false,
        ),
        (
            ImageValidationError::AllocLimitExceeded {
                required: Some(2048),
                limit: 1024,
            },
            true,
            ErrorCategory::InvalidInput,
            false,
        ),
        (
            ImageValidationError::AllocLimitExceeded {
                required: None,
                limit: 1024,
            },
            true,
            ErrorCategory::InvalidInput,
            false,
        ),
        (
            ImageValidationError::InvalidContainer {
                format: ImageFormat::Tiff,
                reason: "ifd_cycle",
            },
            true,
            ErrorCategory::Codec,
            false,
        ),
        (
            ImageValidationError::DecodeFailed {
                format: ImageFormat::Jpeg,
            },
            true,
            ErrorCategory::Codec,
            false,
        ),
        (
            ImageValidationError::Io {
                operation: "read",
                kind: std::io::ErrorKind::PermissionDenied,
            },
            false,
            ErrorCategory::Auth,
            false,
        ),
        (
            ImageValidationError::Io {
                operation: "read",
                kind: std::io::ErrorKind::TimedOut,
            },
            false,
            ErrorCategory::Timeout,
            true,
        ),
        (
            ImageValidationError::Io {
                operation: "read",
                kind: std::io::ErrorKind::InvalidInput,
            },
            false,
            ErrorCategory::InvalidInput,
            false,
        ),
        (
            ImageValidationError::Io {
                operation: "read",
                kind: std::io::ErrorKind::Interrupted,
            },
            false,
            ErrorCategory::Unavailable,
            true,
        ),
        (
            ImageValidationError::Io {
                operation: "read",
                kind: std::io::ErrorKind::NotFound,
            },
            false,
            ErrorCategory::Io,
            false,
        ),
        (
            ImageValidationError::OutOfMemory,
            false,
            ErrorCategory::Unavailable,
            true,
        ),
        (
            ImageValidationError::InvalidConfig { field: "max_side" },
            false,
            ErrorCategory::Config,
            false,
        ),
        (
            ImageValidationError::RuntimeRequired,
            false,
            ErrorCategory::Config,
            false,
        ),
        (
            ImageValidationError::PoolUnavailable,
            false,
            ErrorCategory::Unavailable,
            true,
        ),
        (
            ImageValidationError::TaskJoin {
                cancelled: false,
                panic: true,
            },
            false,
            ErrorCategory::Internal,
            false,
        ),
        (
            ImageValidationError::TaskJoin {
                cancelled: true,
                panic: false,
            },
            false,
            ErrorCategory::Internal,
            false,
        ),
        (
            ImageValidationError::TaskJoin {
                cancelled: false,
                panic: false,
            },
            false,
            ErrorCategory::Internal,
            false,
        ),
    ];
    for (err, is_client, cat, retryable) in err_cases {
        assert_eq!(err.is_client_error(), is_client, "{err:?}");
        assert_eq!(err.category(), cat, "{err:?}");
        assert!(!err.error_code().is_empty());
        assert!(!err.to_string().is_empty());
        assert_eq!(err.is_retryable(), retryable, "{err:?}");
        assert!(std::error::Error::source(&err).is_none());
    }
}

#[cfg(all(feature = "png", feature = "jpeg", feature = "gif", feature = "bmp"))]
#[test]
fn v410_validate_image_bytes_works() {
    use axutils_image::validate_image_bytes;

    let png = encode_rgba_png(10, 8, [10, 20, 30, 255]);
    let info = validate_image_bytes(&png, &[ImageFormat::Png], &ImageLimits::default()).unwrap();
    assert_eq!(info.format, ImageFormat::Png);
    assert_eq!((info.width, info.height), (10, 8));

    // 关闭严格尾标记时，允许尾部附带额外字节通过解码校验。
    let mut png_extra = png.clone();
    png_extra.extend_from_slice(b"pad");
    let relaxed = ImageLimits::new().with_require_strict_trailer(false);
    assert_eq!(
        validate_image_bytes(&png_extra, &[ImageFormat::Png], &relaxed).unwrap(),
        info
    );

    // PNG / JPEG / BMP / GIF 预算超限与损坏载荷失败路径。
    let tiny_alloc = ImageLimits::new().with_max_alloc_bytes(4).unwrap();
    assert!(matches!(
        validate_image_bytes(&png, &[ImageFormat::Png], &tiny_alloc),
        Err(ImageValidationError::AllocLimitExceeded { .. })
    ));
    let tiny_pixels = ImageLimits::new().with_max_pixels(16).unwrap();
    assert!(matches!(
        validate_image_bytes(&png, &[ImageFormat::Png], &tiny_pixels),
        Err(ImageValidationError::DimensionLimitExceeded { .. })
    ));

    let mut corrupt_png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3];
    corrupt_png.extend_from_slice(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82]);
    assert!(matches!(
        validate_image_bytes(&corrupt_png, &[ImageFormat::Png], &ImageLimits::default()),
        Err(ImageValidationError::DecodeFailed {
            format: ImageFormat::Png
        })
    ));

    let corrupt_jpeg = [0xff_u8, 0xd8, 0xff, 0xe0, 0x00, 0x02, 0xff, 0xd9];
    assert!(matches!(
        validate_image_bytes(&corrupt_jpeg, &[ImageFormat::Jpeg], &ImageLimits::default()),
        Err(ImageValidationError::DecodeFailed {
            format: ImageFormat::Jpeg
        })
    ));

    let bmp = encode_bmp(8, 8);
    assert!(matches!(
        validate_image_bytes(&bmp, &[ImageFormat::Bmp], &tiny_alloc),
        Err(ImageValidationError::AllocLimitExceeded { .. })
    ));
    assert!(matches!(
        validate_image_bytes(
            b"BM\x00\x00\x01\x02",
            &[ImageFormat::Bmp],
            &ImageLimits::default()
        ),
        Err(ImageValidationError::DecodeFailed {
            format: ImageFormat::Bmp
        })
    ));

    let gif = encode_gif(8, 8, 3);
    assert!(matches!(
        validate_image_bytes(
            &gif,
            &[ImageFormat::Gif],
            &ImageLimits::new().with_max_frames(2).unwrap()
        ),
        Err(ImageValidationError::FrameLimitExceeded { max_frames: 2 })
    ));
    assert!(matches!(
        validate_image_bytes(
            &gif,
            &[ImageFormat::Gif],
            &ImageLimits::new().with_max_total_pixels(100).unwrap()
        ),
        Err(ImageValidationError::TotalPixelLimitExceeded {
            max_total_pixels: 100
        })
    ));
    assert!(matches!(
        validate_image_bytes(
            b"GIF89a\x00\x00\x3b",
            &[ImageFormat::Gif],
            &ImageLimits::default()
        ),
        Err(ImageValidationError::DecodeFailed {
            format: ImageFormat::Gif
        })
    ));
}

#[cfg(all(feature = "async", feature = "png"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v410_rs1_validate_with_owner_preserves_raii_on_cancel_and_returns_owner() {
    use std::{
        fs::File,
        future::Future,
        pin::pin,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        task::{Context, Poll, Waker},
        time::Duration,
    };
    use tokio::{
        task::spawn_blocking,
        time::{Instant, sleep},
    };

    #[derive(Debug)]
    struct OwnerGuard {
        file: File,
        dropped: Arc<AtomicBool>,
        drop_saw_zero_permits: Option<(ImageValidationPool, Arc<AtomicBool>)>,
    }
    impl OwnerGuard {
        fn new(file: File, dropped: Arc<AtomicBool>) -> Self {
            Self {
                file,
                dropped,
                drop_saw_zero_permits: None,
            }
        }
    }
    impl Drop for OwnerGuard {
        fn drop(&mut self) {
            if let Some((pool, flag)) = &self.drop_saw_zero_permits {
                flag.store(pool.available_permits() == 0, Ordering::SeqCst);
            }
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    let png = encode_rgba_png(16, 12, [1, 2, 3, 255]);
    let (temp_guard, _f) = TempFileGuard::write_bytes("rs1_owner", &png);
    let pool = ImageValidationPool::new(1).unwrap();

    // 1. 正常校验成功并完整归还 owner。
    let dropped_ok = Arc::new(AtomicBool::new(false));
    let owner_ok = OwnerGuard::new(temp_guard.reopen_read(), Arc::clone(&dropped_ok));
    let (info, returned_owner) = pool
        .validate_with_owner(
            owner_ok,
            |o| &o.file,
            vec![ImageFormat::Png],
            ImageLimits::default(),
        )
        .await
        .expect("validate_with_owner ok");
    assert_eq!((info.width, info.height), (16, 12));
    assert!(!dropped_ok.load(Ordering::SeqCst));
    drop(returned_owner);
    assert!(dropped_ok.load(Ordering::SeqCst));
    assert_eq!(pool.available_permits(), 1);

    // 2. 业务校验失败（如不允许的格式）时仍完整归还 Some(owner)。
    let dropped_err = Arc::new(AtomicBool::new(false));
    let owner_err = OwnerGuard::new(temp_guard.reopen_read(), Arc::clone(&dropped_err));
    let (err, returned_opt) = pool
        .validate_with_owner(
            owner_err,
            |o| &o.file,
            vec![ImageFormat::Jpeg],
            ImageLimits::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ImageValidationError::FormatNotAllowed {
            format: ImageFormat::Png
        }
    );
    let returned_err_owner = returned_opt.expect("owner returned on validation error");
    assert!(!dropped_err.load(Ordering::SeqCst));
    drop(returned_err_owner);
    assert!(dropped_err.load(Ordering::SeqCst));

    // 3. 核心 RS-1 回归测试：阻塞校验进行中外层 Future 被取消，owner 绝不在校验结束前 Drop，
    //    且校验结束后在 OwnerGuard::drop 内直接观测到 available_permits() == 0（先 owner 后 permit）。
    let dropped_cancel = Arc::new(AtomicBool::new(false));
    let saw_zero_on_drop = Arc::new(AtomicBool::new(false));
    let owner_cancel = OwnerGuard {
        file: temp_guard.reopen_read(),
        dropped: Arc::clone(&dropped_cancel),
        drop_saw_zero_permits: Some((pool.clone(), Arc::clone(&saw_zero_on_drop))),
    };
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();

    let fut_handle = tokio::spawn({
        let pool = pool.clone();
        async move {
            let mut fut = Box::pin(pool.validate_with_owner(
                owner_cancel,
                move |o| {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                    &o.file
                },
                vec![ImageFormat::Png],
                ImageLimits::default(),
            ));
            // 等待进入阻塞线程，然后立刻 drop(fut) 模拟外层请求超时取消。
            tokio::select! {
                _ = &mut fut => panic!("should stay blocked until released"),
                _ = spawn_blocking(move || entered_rx.recv().unwrap()) => {
                    drop(fut);
                }
            }
        }
    });
    fut_handle.await.unwrap();

    // 排队等待许可期间取消外层 Future：未进入阻塞线程，owner 随 Future 立即安全释放。
    let dropped_queued = Arc::new(AtomicBool::new(false));
    let owner_queued = OwnerGuard::new(temp_guard.reopen_read(), Arc::clone(&dropped_queued));
    let mut queued_fut = Box::pin(pool.validate_with_owner(
        owner_queued,
        |o| &o.file,
        vec![ImageFormat::Png],
        ImageLimits::default(),
    ));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(queued_fut.as_mut().poll(&mut cx), Poll::Pending));
    assert!(!dropped_queued.load(Ordering::SeqCst));
    drop(queued_fut);
    assert!(dropped_queued.load(Ordering::SeqCst));

    // 外层 Future 已取消，但阻塞校验尚未放行：owner 必须仍存活，permit 必须仍被占用。
    sleep(Duration::from_millis(30)).await;
    assert!(
        !dropped_cancel.load(Ordering::SeqCst),
        "owner must NOT drop while blocking validation is still running"
    );
    assert_eq!(pool.available_permits(), 0);

    // 放行阻塞校验：校验结束后严格先 Drop owner（此时 permit 仍为 0），再释放 permit。
    release_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while pool.available_permits() != 1 && Instant::now() < deadline {
        sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(pool.available_permits(), 1);
    assert!(dropped_cancel.load(Ordering::SeqCst));
    assert!(
        saw_zero_on_drop.load(Ordering::SeqCst),
        "owner must drop strictly BEFORE permit is released"
    );

    // 4. 阻塞闭包内 panic 路径：返回 TaskJoin { panic: true } 且先 Drop owner 再归还 permit。
    let dropped_panic = Arc::new(AtomicBool::new(false));
    let panic_saw_zero = Arc::new(AtomicBool::new(false));
    let owner_panic = OwnerGuard {
        file: temp_guard.reopen_read(),
        dropped: Arc::clone(&dropped_panic),
        drop_saw_zero_permits: Some((pool.clone(), Arc::clone(&panic_saw_zero))),
    };
    let (panic_err, panic_owner) = pool
        .validate_with_owner(
            owner_panic,
            |_| panic!("simulated as_file panic"),
            vec![ImageFormat::Png],
            ImageLimits::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        panic_err,
        ImageValidationError::TaskJoin {
            cancelled: false,
            panic: true
        }
    );
    assert!(panic_owner.is_none());
    assert!(dropped_panic.load(Ordering::SeqCst));
    assert!(panic_saw_zero.load(Ordering::SeqCst));
    assert_eq!(pool.available_permits(), 1);

    // 5. 无 Tokio runtime 时 validate_with_owner 归还 Some(owner) 且 validate_bytes 返回 RuntimeRequired。
    let pool_clone = pool.clone();
    let no_rt_file = temp_guard.reopen_read();
    let png_for_no_rt = png.clone();
    std::thread::spawn(move || {
        let dropped = Arc::new(AtomicBool::new(false));
        let owner = OwnerGuard::new(no_rt_file, Arc::clone(&dropped));
        let mut fut = pin!(pool_clone.validate_with_owner(
            owner,
            |o| &o.file,
            vec![ImageFormat::Png],
            ImageLimits::default()
        ));
        let mut cx = Context::from_waker(Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(Err((err, Some(returned)))) => {
                assert_eq!(err, ImageValidationError::RuntimeRequired);
                assert!(!dropped.load(Ordering::SeqCst));
                drop(returned);
                assert!(dropped.load(Ordering::SeqCst));
            }
            other => panic!("unexpected poll result: {other:?}"),
        }

        let mut bytes_fut = pin!(pool_clone.validate_bytes(
            png_for_no_rt,
            vec![ImageFormat::Png],
            ImageLimits::default()
        ));
        assert_eq!(
            bytes_fut.as_mut().poll(&mut cx),
            Poll::Ready(Err(ImageValidationError::RuntimeRequired))
        );
    })
    .join()
    .unwrap();

    // 6. validate_bytes 异步池入口。
    let info_bytes = pool
        .validate_bytes(png, vec![ImageFormat::Png], ImageLimits::default())
        .await
        .unwrap();
    assert_eq!((info_bytes.width, info_bytes.height), (16, 12));
    assert_eq!(pool.available_permits(), 1);
}
