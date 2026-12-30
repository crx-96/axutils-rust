//! `axutils-codec` 单一集成测试，覆盖默认零依赖能力与全部 5 个正交 feature 组合。

use std::{
    alloc::{GlobalAlloc, Layout, System},
    borrow::Cow,
    cell::Cell,
    error::Error,
};

use axutils_codec::{CodecError, TextEncoding, hex};
use axutils_core::error::{ErrorCategory, ErrorMeta};

thread_local! {
    static TRACK_ALLOCS: Cell<bool> = const { Cell::new(false) };
    static THREAD_ALLOC_COUNT: Cell<usize> = const { Cell::new(0) };
}

struct ThreadCountingAllocator;

unsafe impl GlobalAlloc for ThreadCountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        TRACK_ALLOCS.with(|tracking| {
            if tracking.get() {
                THREAD_ALLOC_COUNT.with(|count| count.set(count.get() + 1));
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        TRACK_ALLOCS.with(|tracking| {
            if tracking.get() {
                THREAD_ALLOC_COUNT.with(|count| count.set(count.get() + 1));
            }
        });
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: ThreadCountingAllocator = ThreadCountingAllocator;

fn measure_allocs<R>(operation: impl FnOnce() -> R) -> (R, usize) {
    THREAD_ALLOC_COUNT.with(|count| count.set(0));
    TRACK_ALLOCS.with(|tracking| tracking.set(true));
    let result = operation();
    TRACK_ALLOCS.with(|tracking| tracking.set(false));
    let count = THREAD_ALLOC_COUNT.with(Cell::get);
    (result, count)
}

fn assert_error_contract(error: &CodecError, expected_code: &str, forbidden_sentinel: &str) {
    assert_eq!(error.category(), ErrorCategory::Codec);
    assert_eq!(error.error_code(), expected_code);
    assert!(!error.is_retryable());
    assert!(!error.is_timeout());
    assert!(error.source().is_none());

    let display = format!("{error}");
    let debug = format!("{error:?}");
    assert!(!display.is_empty());
    assert!(!display.contains(forbidden_sentinel));
    assert!(!debug.contains(forbidden_sentinel));
}

#[test]
fn hex_encode_decode_roundtrip_and_fixed() {
    assert_eq!(hex::encode_lower([]).unwrap(), "");
    assert_eq!(hex::encode_upper([]).unwrap(), "");
    assert_eq!(hex::encode_lower([0x00, 0x0A, 0xFF]).unwrap(), "000aff");
    assert_eq!(hex::encode_upper([0x00, 0x0A, 0xFF]).unwrap(), "000AFF");
    assert_eq!(hex::encode_lower_fixed(&[]), "");
    assert_eq!(
        hex::encode_lower_fixed(&[0xDE, 0xAD, 0xBE, 0xEF]),
        "deadbeef"
    );

    let all_bytes: Vec<u8> = (0u8..=255).collect();
    let (lower, lower_allocs) = measure_allocs(|| hex::encode_lower(&all_bytes).unwrap());
    assert_eq!(lower_allocs, 1);
    assert_eq!(lower.len(), lower.capacity());
    let upper = hex::encode_upper(&all_bytes).unwrap();
    let (decoded_lower, decode_allocs) = measure_allocs(|| hex::decode(&lower).unwrap());
    assert_eq!(decode_allocs, 1);
    assert_eq!(decoded_lower.len(), decoded_lower.capacity());
    assert_eq!(decoded_lower, all_bytes);
    assert_eq!(hex::decode(&upper).unwrap(), all_bytes);
    assert_eq!(hex::decode("00FfAa").unwrap(), vec![0x00, 0xFF, 0xAA]);
    assert_eq!(hex::decode("").unwrap(), Vec::<u8>::new());
}

#[test]
fn hex_decode_rejects_invalid_inputs_and_redacts_errors() {
    let sentinel_err = hex::decode("SENTINEL_HEX").unwrap_err();
    assert_eq!(sentinel_err, CodecError::InvalidHex { position: 0 });
    assert_error_contract(&sentinel_err, "codec_invalid_hex", "SENTINEL_HEX");

    let odd_err = hex::decode("abc").unwrap_err();
    assert_eq!(odd_err, CodecError::OddHexLength { length: 3 });
    assert_eq!(format!("{odd_err}"), "hex string has odd length 3");
    assert_error_contract(&odd_err, "codec_odd_hex_length", "abc");

    let odd_invalid = hex::decode("zzz").unwrap_err();
    assert_eq!(odd_invalid, CodecError::OddHexLength { length: 3 });

    for (input, position) in [("zz", 0), ("0g", 1), ("00ff!0", 4), ("0x0f", 1), (" 0", 0)] {
        let error = hex::decode(input).unwrap_err();
        assert_eq!(error, CodecError::InvalidHex { position });
        assert_error_contract(&error, "codec_invalid_hex", "SENTINEL");
    }
    let prefix_err = hex::decode("0x0f").unwrap_err();
    assert!(!format!("{prefix_err}").contains("0x0f"));
    let space_err = hex::decode("0f 0ff").unwrap_err();
    assert_eq!(space_err, CodecError::InvalidHex { position: 2 });
    assert!(!format!("{space_err}").contains("0f 0ff"));
    let odd_space_err = hex::decode("0f 0f").unwrap_err();
    assert_eq!(odd_space_err, CodecError::OddHexLength { length: 5 });

    let overflow_err = CodecError::OutputTooLarge {
        operation: "hex_encode",
    };
    assert_error_contract(&overflow_err, "codec_output_too_large", "SENTINEL_SECRET");
    assert!(format!("{overflow_err}").contains("hex_encode"));
}

#[test]
fn utf8_text_encoding_roundtrip_and_zero_copy_helpers() {
    assert_eq!(TextEncoding::Utf8.as_str(), "UTF-8");

    let input = "你好，axutils 4.0";
    let encoded = TextEncoding::Utf8.encode(input).unwrap();
    assert_eq!(TextEncoding::Utf8.decode(&encoded).unwrap(), input);

    let cow = TextEncoding::Utf8.encode_cow(input).unwrap();
    assert!(matches!(cow, Cow::Borrowed(_)));
    assert_eq!(cow.as_ref(), input.as_bytes());

    let decoded_vec = TextEncoding::Utf8.decode_vec(encoded).unwrap();
    assert_eq!(decoded_vec, input);

    let with_bom = "\u{feff}hi";
    let bom_bytes = TextEncoding::Utf8.encode(with_bom).unwrap();
    assert_eq!(bom_bytes, with_bom.as_bytes());
    assert_eq!(TextEncoding::Utf8.decode(&bom_bytes).unwrap(), with_bom);

    let err = TextEncoding::Utf8.decode([b'a', 0xFF]).unwrap_err();
    assert_eq!(
        err,
        CodecError::TextDecodeInvalid {
            encoding: "UTF-8",
            position: Some(1),
        }
    );
    assert_error_contract(&err, "codec_text_decode_invalid", "SENTINEL");
    assert!(format!("{err}").contains("position 1"));

    let vec_err = TextEncoding::Utf8
        .decode_vec(vec![b'o', b'k', 0xC3])
        .unwrap_err();
    assert_eq!(
        vec_err,
        CodecError::TextDecodeInvalid {
            encoding: "UTF-8",
            position: Some(2),
        }
    );
}

#[cfg(feature = "charset")]
#[test]
fn charset_whatwg_variants_roundtrip_and_errors() {
    let cases = [
        (TextEncoding::Gbk, "GBK", "简体中文"),
        (TextEncoding::Gb18030, "gb18030", "简体中文𠀀"),
        (TextEncoding::Big5, "Big5", "繁體中文"),
        (TextEncoding::ShiftJis, "Shift_JIS", "日本語"),
        (TextEncoding::EucKr, "EUC-KR", "한국어"),
        (TextEncoding::Windows1252, "windows-1252", "café"),
    ];

    for (encoding, label, sample) in cases {
        assert_eq!(encoding.as_str(), label);

        let bytes = encoding.encode(sample).unwrap();
        assert_eq!(encoding.decode(&bytes).unwrap(), sample);

        let cow = encoding.encode_cow(sample).unwrap();
        assert!(matches!(cow, Cow::Owned(_)));
        assert_eq!(encoding.decode_vec(cow.into_owned()).unwrap(), sample);
    }

    let unmappable = TextEncoding::Gbk.encode("你𠀀").unwrap_err();
    assert_eq!(
        unmappable,
        CodecError::TextEncodeUnmappable {
            encoding: "GBK",
            position: "你𠀀".len(),
        }
    );
    assert_error_contract(&unmappable, "codec_text_encode_unmappable", "你𠀀");

    let malformed = TextEncoding::Gbk.decode([0xFF, 0xFF]).unwrap_err();
    assert_eq!(
        malformed,
        CodecError::TextDecodeInvalid {
            encoding: "GBK",
            position: None,
        }
    );
    assert_error_contract(&malformed, "codec_text_decode_invalid", "SENTINEL");
    assert_eq!(format!("{malformed}"), "invalid GBK byte sequence");
}

#[cfg(feature = "base64")]
#[test]
fn base64_all_variants_and_strict_rejection() {
    use axutils_codec::base64::{self, Base64Alphabet, Base64Options};

    let cases = [
        ("", "", ""),
        ("f", "Zg==", "Zg"),
        ("fo", "Zm8=", "Zm8"),
        ("foo", "Zm9v", "Zm9v"),
        ("foob", "Zm9vYg==", "Zm9vYg"),
        ("fooba", "Zm9vYmE=", "Zm9vYmE"),
        ("foobar", "Zm9vYmFy", "Zm9vYmFy"),
    ];

    for (options, padded) in [
        (Base64Options::STANDARD, true),
        (Base64Options::STANDARD_NO_PAD, false),
        (Base64Options::URL_SAFE, true),
        (Base64Options::URL_SAFE_NO_PAD, false),
    ] {
        for (plain, padded_expected, no_pad_expected) in cases {
            let expected = if padded {
                padded_expected
            } else {
                no_pad_expected
            };
            assert_eq!(base64::encode(plain, options).unwrap(), expected);
            assert_eq!(base64::decode(expected, options).unwrap(), plain.as_bytes());
        }
    }

    let constructed = Base64Options::new(Base64Alphabet::UrlSafe, false);
    assert_eq!(constructed, Base64Options::URL_SAFE_NO_PAD);
    assert_eq!(constructed.alphabet(), Base64Alphabet::UrlSafe);
    assert!(!constructed.padding());

    let raw = &[0xFB, 0xFF, 0xFE];
    let std_encoded = base64::encode(raw, Base64Options::STANDARD).unwrap();
    let url_encoded = base64::encode(raw, Base64Options::URL_SAFE).unwrap();
    let url_no_pad = base64::encode(raw, Base64Options::URL_SAFE_NO_PAD).unwrap();
    assert!(std_encoded.contains('+') || std_encoded.contains('/'));
    assert!(!url_encoded.contains('+') && !url_encoded.contains('/'));
    assert!(!url_no_pad.contains('+') && !url_no_pad.contains('/') && !url_no_pad.contains('='));
    assert_eq!(
        base64::decode(&url_encoded, Base64Options::URL_SAFE).unwrap(),
        raw
    );
    assert_eq!(
        base64::decode(&url_no_pad, Base64Options::URL_SAFE_NO_PAD).unwrap(),
        raw
    );

    let cross_alphabet = base64::decode(&std_encoded, Base64Options::URL_SAFE).unwrap_err();
    assert_error_contract(&cross_alphabet, "codec_base64_decode", &std_encoded);

    let invalid_cases = [
        ("Zm9vYg", Base64Options::STANDARD, None),
        ("Zm9vYg==", Base64Options::STANDARD_NO_PAD, None),
        ("Zm9v!g==", Base64Options::STANDARD, Some(4)),
        ("Zm9vYh==", Base64Options::STANDARD, Some(5)),
        (" Zg==", Base64Options::STANDARD, Some(0)),
        ("Zg==\n", Base64Options::STANDARD, Some(4)),
        ("=Zg==", Base64Options::STANDARD, Some(0)),
        ("Z=g=", Base64Options::STANDARD, Some(1)),
    ];

    for (input, options, expected_pos) in invalid_cases {
        let error = base64::decode(input, options).unwrap_err();
        assert_eq!(
            error,
            CodecError::Base64Decode {
                position: expected_pos,
            },
            "input = {input:?}"
        );
        assert_error_contract(&error, "codec_base64_decode", "SECRET_MARKER");
        match expected_pos {
            Some(pos) => assert!(format!("{error}").contains(&format!("position {pos}"))),
            None => assert_eq!(format!("{error}"), "invalid base64 input"),
        }
    }

    let encoded_text =
        base64::encode_text("foobar", TextEncoding::Utf8, Base64Options::STANDARD).unwrap();
    assert_eq!(encoded_text, "Zm9vYmFy");
    assert_eq!(
        base64::decode_text(&encoded_text, TextEncoding::Utf8, Base64Options::STANDARD).unwrap(),
        "foobar"
    );

    let bad_utf8_b64 = base64::encode([0xFF, 0xFE], Base64Options::STANDARD).unwrap();
    let decode_text_err =
        base64::decode_text(&bad_utf8_b64, TextEncoding::Utf8, Base64Options::STANDARD)
            .unwrap_err();
    assert_eq!(
        decode_text_err,
        CodecError::TextDecodeInvalid {
            encoding: "UTF-8",
            position: Some(0),
        }
    );
}

#[cfg(all(feature = "base64", feature = "charset"))]
#[test]
fn base64_text_interoperates_with_charset() {
    use axutils_codec::base64::{self, Base64Options};

    let sample = "中文GBK测试";
    let encoded =
        base64::encode_text(sample, TextEncoding::Gbk, Base64Options::URL_SAFE_NO_PAD).unwrap();
    assert_eq!(
        base64::decode_text(&encoded, TextEncoding::Gbk, Base64Options::URL_SAFE_NO_PAD).unwrap(),
        sample
    );

    let unmappable_err =
        base64::encode_text("𠀀", TextEncoding::Gbk, Base64Options::STANDARD).unwrap_err();
    assert_error_contract(&unmappable_err, "codec_text_encode_unmappable", "𠀀");
}

#[cfg(feature = "int")]
#[test]
fn int_formats_parses_all_12_types_and_zero_alloc_paths() {
    use axutils_codec::int::{self, IntegerBuffer, IntegerValue};

    macro_rules! assert_round_trip {
        ($($type:ty => [$($value:expr),+ $(,)?]),+ $(,)?) => {
            $(
                $(
                    let value: $type = $value;
                    let text = int::integer_to_string(value);
                    assert_eq!(text.len(), text.capacity());
                    let parsed: $type = int::string_to_integer(&text).unwrap();
                    assert_eq!(parsed, value);
                )+
            )+
        };
    }

    assert_round_trip!(
        i8 => [i8::MIN, -1, 0, i8::MAX],
        i16 => [i16::MIN, -1, 0, i16::MAX],
        i32 => [i32::MIN, -1, 0, i32::MAX],
        i64 => [i64::MIN, -1, 0, i64::MAX],
        i128 => [i128::MIN, -1, 0, i128::MAX],
        isize => [isize::MIN, -1, 0, isize::MAX],
        u8 => [0, 1, u8::MAX],
        u16 => [0, 1, u16::MAX],
        u32 => [0, 1, u32::MAX],
        u64 => [0, 1, u64::MAX],
        u128 => [0, 1, u128::MAX],
        usize => [0, 1, usize::MAX],
    );

    for invalid in ["", " 1", "1 ", "1x"] {
        assert!(int::string_to_integer::<i32>(invalid).is_err());
    }
    assert!(int::string_to_integer::<u32>("-1").is_err());
    assert!(int::string_to_integer::<i8>("-129").is_err());
    assert!(int::string_to_integer::<u8>("256").is_err());

    let mut buffer = IntegerBuffer::default();
    assert!(!format!("{buffer:?}").is_empty());
    assert_eq!(
        <u16 as IntegerValue>::format_into(65535, &mut buffer),
        "65535"
    );

    let (borrowed, borrowed_allocs) = measure_allocs(|| {
        let slice = int::integer_to_str(i64::MIN, &mut buffer);
        slice.len()
    });
    assert_eq!(borrowed, "-9223372036854775808".len());
    assert_eq!(borrowed_allocs, 0);

    let mut output = String::with_capacity(64);
    let ((), append_allocs) = measure_allocs(|| int::append_integer(&mut output, i128::MIN));
    assert_eq!(output, i128::MIN.to_string());
    assert_eq!(append_allocs, 0);
}

#[cfg(feature = "float")]
#[test]
fn float_zmij_roundtrip_special_values_and_exact_alloc() {
    use axutils_codec::float::{self, FloatBuffer, FloatValue};

    for value in [
        0.0_f64,
        -0.0,
        1.25,
        -12345.5,
        1.0e-30,
        1.0e30,
        f64::MIN_POSITIVE,
        f64::MAX,
        -f64::MAX,
    ] {
        let text = float::float_to_string(value);
        assert_eq!(text.len(), text.capacity(), "exact alloc for {value}");
        let parsed: f64 = float::string_to_float(&text).unwrap();
        assert_eq!(parsed.to_bits(), value.to_bits(), "text: {text}");
    }

    for value in [
        0.0_f32,
        -0.0,
        1.25,
        -12345.5,
        1.0e-20,
        1.0e20,
        f32::MIN_POSITIVE,
        f32::MAX,
        -f32::MAX,
    ] {
        let text = float::float_to_string(value);
        assert_eq!(text.len(), text.capacity(), "exact alloc for {value}");
        let parsed: f32 = float::string_to_float(&text).unwrap();
        assert_eq!(parsed.to_bits(), value.to_bits(), "text: {text}");
    }

    assert_eq!(float::float_to_string(-0.0_f64), "-0.0");
    assert!(
        float::string_to_float::<f64>(&float::float_to_string(f64::NAN))
            .unwrap()
            .is_nan()
    );
    assert_eq!(
        float::string_to_float::<f64>(&float::float_to_string(f64::INFINITY)).unwrap(),
        f64::INFINITY
    );
    assert_eq!(
        float::string_to_float::<f64>(&float::float_to_string(f64::NEG_INFINITY)).unwrap(),
        f64::NEG_INFINITY
    );
    assert_eq!(
        float::string_to_float::<f64>("1e9999").unwrap(),
        f64::INFINITY
    );
    assert_eq!(float::string_to_float::<f64>("1e-9999").unwrap(), 0.0);

    for invalid in ["", " 1.0", "1.0 ", "1.0x"] {
        assert!(float::string_to_float::<f64>(invalid).is_err());
    }

    let mut buffer = FloatBuffer::default();
    assert!(!format!("{buffer:?}").is_empty());
    assert_eq!(<f64 as FloatValue>::format_into(2.5, &mut buffer), "2.5");

    let (borrowed_len, borrowed_allocs) =
        measure_allocs(|| float::float_to_str(-1.25_f64, &mut buffer).len());
    assert_eq!(borrowed_len, 5);
    assert_eq!(borrowed_allocs, 0);

    let mut output = String::with_capacity(64);
    let ((), append_allocs) = measure_allocs(|| float::append_float(&mut output, -0.5_f64));
    assert_eq!(output, "-0.5");
    assert_eq!(append_allocs, 0);

    let (owned, owned_allocs) = measure_allocs(|| float::float_to_string(123.456_f64));
    assert_eq!(owned, "123.456");
    assert_eq!(owned_allocs, 1);
    assert_eq!(owned.len(), owned.capacity());
}

#[cfg(feature = "uuid")]
#[test]
fn uuid_parse_format_and_zero_alloc_paths() {
    use axutils_codec::uuid::{self, UuidBuffer};

    const CANONICAL: &str = "550e8400-e29b-41d4-a716-446655440000";
    let expected = uuid::string_to_uuid(CANONICAL).unwrap();

    for input in [
        CANONICAL,
        "550e8400e29b41d4a716446655440000",
        "urn:uuid:550e8400-e29b-41d4-a716-446655440000",
        "{550e8400-e29b-41d4-a716-446655440000}",
        "550E8400-E29B-41D4-A716-446655440000",
    ] {
        assert_eq!(uuid::string_to_uuid(input).unwrap(), expected);
    }

    for invalid in [
        "",
        "550e8400-e29b-41d4-a716-44665544000",
        "550e8400-e29b-41d4-a716-44665544000g",
        "550e8400_e29b-41d4-a716-446655440000",
        " 550e8400-e29b-41d4-a716-446655440000",
    ] {
        assert!(
            uuid::string_to_uuid(invalid).is_err(),
            "input = {invalid:?}"
        );
    }

    let mut buffer = UuidBuffer::default();
    assert!(!format!("{buffer:?}").is_empty());

    let (borrowed_len, borrowed_allocs) =
        measure_allocs(|| uuid::uuid_to_str(&expected, &mut buffer).len());
    assert_eq!(borrowed_len, 36);
    assert_eq!(borrowed_allocs, 0);
    assert_eq!(uuid::uuid_to_str(&expected, &mut buffer), CANONICAL);

    let mut output = String::with_capacity(64);
    let ((), append_allocs) = measure_allocs(|| uuid::append_uuid(&mut output, &expected));
    assert_eq!(output, CANONICAL);
    assert_eq!(append_allocs, 0);

    let (owned, owned_allocs) = measure_allocs(|| uuid::uuid_to_string(&expected));
    assert_eq!(owned, CANONICAL);
    assert_eq!(owned_allocs, 1);
    assert_eq!(owned.capacity(), 36);
}

#[cfg(feature = "serde")]
#[test]
fn serde_decimal_i64_and_patch_helpers() {
    use axutils_codec::serde::{decimal_i64, patch};
    use serde::Deserialize;

    #[derive(Debug, PartialEq, Deserialize)]
    struct SingleDto {
        #[serde(deserialize_with = "decimal_i64::deserialize")]
        id: i64,
    }

    #[derive(Debug, PartialEq, Deserialize)]
    struct OptDto {
        #[serde(default, deserialize_with = "decimal_i64::deserialize_option")]
        id: Option<i64>,
    }

    #[derive(Debug, PartialEq, Deserialize)]
    struct PatchIdDto {
        #[serde(default, deserialize_with = "decimal_i64::deserialize_option_patch")]
        parent_id: Option<Option<i64>>,
    }

    #[derive(Debug, PartialEq, Deserialize)]
    struct VecDto {
        #[serde(deserialize_with = "decimal_i64::deserialize_vec")]
        ids: Vec<i64>,
    }

    #[derive(Debug, PartialEq, Deserialize)]
    struct PatchFieldsDto {
        #[serde(default, deserialize_with = "patch::deserialize_present")]
        title: Option<String>,
        #[serde(default, deserialize_with = "patch::deserialize_present")]
        note: Option<Option<String>>,
    }

    assert_eq!(
        serde_json::from_str::<SingleDto>(r#"{"id":"0"}"#).unwrap(),
        SingleDto { id: 0 }
    );
    assert_eq!(
        serde_json::from_str::<SingleDto>(r#"{"id":"9007199254740993"}"#).unwrap(),
        SingleDto {
            id: 9_007_199_254_740_993
        }
    );
    assert_eq!(
        serde_json::from_str::<SingleDto>(&format!(r#"{{"id":"{}"}}"#, i64::MAX)).unwrap(),
        SingleDto { id: i64::MAX }
    );

    let overflow_json = format!(r#"{{"id":"{}"}}"#, i64::MAX as u64 + 1);
    assert!(serde_json::from_str::<SingleDto>(&overflow_json).is_err());

    for invalid_json in [
        r#"{"id":""}"#,
        r#"{"id":"-1"}"#,
        r#"{"id":"+1"}"#,
        r#"{"id":" 1"}"#,
        r#"{"id":"1 "}"#,
        r#"{"id":"1 2"}"#,
        r#"{"id":"a1"}"#,
        r#"{"id":"0x1"}"#,
        r#"{"id":"SECRET_BAD_ID"}"#,
        r#"{"id":42}"#,
        r#"{"id":true}"#,
        r#"{"id":null}"#,
    ] {
        let err = serde_json::from_str::<SingleDto>(invalid_json).unwrap_err();
        assert!(
            !err.to_string().contains("SECRET_BAD_ID"),
            "error leaked raw value: {err}"
        );
    }

    assert_eq!(
        serde_json::from_str::<OptDto>("{}").unwrap(),
        OptDto { id: None }
    );
    assert_eq!(
        serde_json::from_str::<OptDto>(r#"{"id":null}"#).unwrap(),
        OptDto { id: None }
    );
    assert_eq!(
        serde_json::from_str::<OptDto>(r#"{"id":"42"}"#).unwrap(),
        OptDto { id: Some(42) }
    );
    assert!(serde_json::from_str::<OptDto>(r#"{"id":"-5"}"#).is_err());

    assert_eq!(
        serde_json::from_str::<PatchIdDto>("{}").unwrap(),
        PatchIdDto { parent_id: None }
    );
    assert_eq!(
        serde_json::from_str::<PatchIdDto>(r#"{"parent_id":null}"#).unwrap(),
        PatchIdDto {
            parent_id: Some(None)
        }
    );
    assert_eq!(
        serde_json::from_str::<PatchIdDto>(r#"{"parent_id":"0"}"#).unwrap(),
        PatchIdDto {
            parent_id: Some(Some(0))
        }
    );
    assert_eq!(
        serde_json::from_str::<PatchIdDto>(r#"{"parent_id":"123"}"#).unwrap(),
        PatchIdDto {
            parent_id: Some(Some(123))
        }
    );
    assert!(serde_json::from_str::<PatchIdDto>(r#"{"parent_id":123}"#).is_err());

    assert_eq!(
        serde_json::from_str::<VecDto>(r#"{"ids":[]}"#).unwrap(),
        VecDto { ids: vec![] }
    );
    assert_eq!(
        serde_json::from_str::<VecDto>(r#"{"ids":["0","1","9223372036854775807"]}"#).unwrap(),
        VecDto {
            ids: vec![0, 1, i64::MAX]
        }
    );
    for invalid_vec in [
        r#"{"ids":["1",""]}"#,
        r#"{"ids":["1","-2"]}"#,
        r#"{"ids":["1"," 2"]}"#,
        r#"{"ids":["1","9223372036854775808"]}"#,
        r#"{"ids":["1",2]}"#,
    ] {
        assert!(serde_json::from_str::<VecDto>(invalid_vec).is_err());
    }

    assert_eq!(
        serde_json::from_str::<PatchFieldsDto>("{}").unwrap(),
        PatchFieldsDto {
            title: None,
            note: None
        }
    );
    assert_eq!(
        serde_json::from_str::<PatchFieldsDto>(r#"{"title":"hello","note":null}"#).unwrap(),
        PatchFieldsDto {
            title: Some("hello".to_owned()),
            note: Some(None)
        }
    );
    assert_eq!(
        serde_json::from_str::<PatchFieldsDto>(r#"{"note":"memo"}"#).unwrap(),
        PatchFieldsDto {
            title: None,
            note: Some(Some("memo".to_owned()))
        }
    );
    assert!(serde_json::from_str::<PatchFieldsDto>(r#"{"title":null}"#).is_err());

    #[derive(Debug, PartialEq, serde::Serialize, Deserialize)]
    struct RoundtripDto {
        #[serde(with = "decimal_i64")]
        id: i64,
        #[serde(
            serialize_with = "decimal_i64::serialize_option",
            deserialize_with = "decimal_i64::deserialize_option"
        )]
        parent_id: Option<i64>,
        #[serde(
            serialize_with = "decimal_i64::serialize_vec",
            deserialize_with = "decimal_i64::deserialize_vec"
        )]
        ids: Vec<i64>,
    }

    let dto = RoundtripDto {
        id: 9_007_199_254_740_993,
        parent_id: Some(42),
        ids: vec![0, i64::MAX],
    };
    let encoded = serde_json::to_string(&dto).unwrap();
    assert_eq!(
        encoded,
        r#"{"id":"9007199254740993","parent_id":"42","ids":["0","9223372036854775807"]}"#
    );
    assert_eq!(serde_json::from_str::<RoundtripDto>(&encoded).unwrap(), dto);

    let none_dto = RoundtripDto {
        id: 1,
        parent_id: None,
        ids: vec![],
    };
    let none_encoded = serde_json::to_string(&none_dto).unwrap();
    assert_eq!(none_encoded, r#"{"id":"1","parent_id":null,"ids":[]}"#);
    assert_eq!(
        serde_json::from_str::<RoundtripDto>(&none_encoded).unwrap(),
        none_dto
    );
}

#[test]
fn hex_decode_fixed_zero_alloc_and_errors() {
    use axutils_codec::{CodecError, hex};
    use axutils_core::error::{ErrorCategory, ErrorMeta};

    let (decoded, allocs) = measure_allocs(|| hex::decode_fixed::<4>("deadBEEF").unwrap());
    assert_eq!(decoded, [0xde, 0xad, 0xbe, 0xef]);
    assert_eq!(allocs, 0);
    assert_eq!(hex::decode_fixed::<0>("").unwrap(), [0u8; 0]);

    let len_err = hex::decode_fixed::<4>("dead").unwrap_err();
    assert_eq!(
        len_err,
        CodecError::InvalidHexLength {
            expected: 8,
            actual: 4
        }
    );
    assert_eq!(len_err.category(), ErrorCategory::Codec);
    assert_eq!(len_err.error_code(), "codec_invalid_hex_length");
    assert!(len_err.to_string().contains("expected 8"));

    let bad_hi = hex::decode_fixed::<2>("zz00").unwrap_err();
    assert_eq!(bad_hi, CodecError::InvalidHex { position: 0 });
    let bad_lo = hex::decode_fixed::<2>("000z").unwrap_err();
    assert_eq!(bad_lo, CodecError::InvalidHex { position: 3 });
}

#[cfg(feature = "base64")]
#[test]
fn base64_encode_into_and_decode_into_reuse_buffers_and_rollback_on_error() {
    use axutils_codec::{
        CodecError,
        base64::{self, Base64Options},
    };

    let mut enc = String::with_capacity(64);
    enc.push_str("b64:");
    let ((), enc_allocs) = measure_allocs(|| {
        base64::encode_into(b"foobar", Base64Options::STANDARD, &mut enc).unwrap()
    });
    assert_eq!(enc_allocs, 0);
    assert_eq!(enc, "b64:Zm9vYmFy");

    let mut dec = Vec::with_capacity(64);
    dec.extend_from_slice(b"raw:");
    let (written, dec_allocs) = measure_allocs(|| {
        base64::decode_into("Zm9vYmFy", Base64Options::STANDARD, &mut dec).unwrap()
    });
    assert_eq!(dec_allocs, 0);
    assert_eq!(written, 6);
    assert_eq!(dec, b"raw:foobar");

    // 错误时不残留任何脏数据或零填充。
    let err = base64::decode_into("!!!invalid!!!", Base64Options::STANDARD, &mut dec).unwrap_err();
    assert!(matches!(err, CodecError::Base64Decode { .. }));
    assert_eq!(dec, b"raw:foobar");
}
