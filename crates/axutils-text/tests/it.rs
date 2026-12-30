//! `axutils-text` 单一集成测试，覆盖默认零依赖能力、全部正交 feature 与 `proptest` 边界验证。

use std::error::Error;

use axutils_core::error::{ErrorCategory, ErrorMeta};
use axutils_text::{TextError, duration, format, mask, validate};
use proptest::prelude::*;

fn assert_text_error_meta(error: &TextError, expected_code: &str) {
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    assert_eq!(error.error_code(), expected_code);
    assert!(!error.is_retryable());
    assert!(!error.is_timeout());
    assert!(error.source().is_none());
    assert!(!format!("{error}").is_empty());
}

#[test]
fn text_error_contract_and_duration_formatting() {
    assert_text_error_meta(&TextError::CapacityExceeded, "text_capacity_exceeded");

    assert_eq!(duration::seconds_to_human(0), "0秒");
    assert_eq!(duration::seconds_to_human(45), "45秒");
    assert_eq!(duration::seconds_to_human(60), "1分钟0秒");
    assert_eq!(duration::seconds_to_human(125), "2分钟5秒");
    assert_eq!(duration::seconds_to_human(3600), "1小时0分钟0秒");
    assert_eq!(duration::seconds_to_human(7325), "2小时2分钟5秒");
    assert_eq!(duration::seconds_to_human(86_400), "1天0小时0分钟0秒");
    assert_eq!(duration::seconds_to_human(90_061), "1天1小时1分钟1秒");
    assert_eq!(
        duration::seconds_to_human(u64::MAX),
        "213503982334601天7小时0分钟15秒"
    );
}

#[test]
fn escape_html_and_replace_placeholders_behavior() {
    assert_eq!(format::escape_html(""), "");
    assert_eq!(
        format::escape_html("纯中文ASCII无特殊字符123"),
        "纯中文ASCII无特殊字符123"
    );
    assert_eq!(
        format::escape_html("中文<&>\"'末尾"),
        "中文&lt;&amp;&gt;&quot;&#39;末尾"
    );
    assert_eq!(format::escape_html("&amp;"), "&amp;amp;");

    assert_eq!(format::replace_placeholders("", &[("{a}", "1")]), "");
    assert_eq!(format::replace_placeholders("原文", &[]), "原文");
    assert_eq!(format::replace_placeholders("原文", &[("", "x")]), "原文");
    assert_eq!(
        format::replace_placeholders(
            "你好，{name}！{unknown}",
            &[("{name}", "{other}"), ("{other}", "不递归展开")],
        ),
        "你好，{other}！{unknown}"
    );
    assert_eq!(
        format::replace_placeholders("ab", &[("a", "X"), ("ab", "Y")]),
        "Xb"
    );
    assert_eq!(
        format::replace_placeholders("无命中", &[("zzz", "1")]),
        "无命中"
    );
}

#[test]
fn mask_and_mask_email_cover_ascii_unicode_stack_and_heap_ranges() {
    assert_eq!(
        mask::mask("13812345678", &[(3, 7)], None),
        Some("138****5678".to_owned())
    );
    assert_eq!(mask::mask("原文", &[], None), Some("原文".to_owned()));
    assert_eq!(
        mask::mask("甲乙丙丁戊己", &[(1, 3), (4, 6)], Some("[隐藏]")),
        Some("甲[隐藏]丁[隐藏]".to_owned())
    );
    assert_eq!(
        mask::mask("abcdef", &[(1, 3), (4, 6)], Some("")),
        Some("ad".to_owned())
    );

    // 超过 8 段 UTF-8 区间触发堆回退路径。
    let many_chars = "甲乙丙丁戊己庚辛壬癸子丑寅卯辰巳午未申酉";
    let nine_ranges: Vec<(usize, usize)> = (0..9).map(|i| (i * 2, i * 2 + 1)).collect();
    let masked = mask::mask(many_chars, &nine_ranges, Some("*")).unwrap();
    assert_eq!(masked.matches('*').count(), 9);
    assert_eq!(masked.chars().count(), many_chars.chars().count());

    for invalid in [
        &[(1, 1)][..],
        &[(2, 1)][..],
        &[(0, 4)][..],
        &[(2, 3), (1, 2)][..],
        &[(0, 2), (1, 3)][..],
    ] {
        assert_eq!(mask::mask("abc", invalid, None), None);
        assert_eq!(mask::mask("甲乙丙", invalid, None), None);
    }

    assert_eq!(
        mask::mask_email("alice+tag@example.com", None),
        Some("ali****@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email("李雷@example.com", None),
        Some("****@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email("alice@example.com", Some(2)),
        Some("a****@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email("alice@example.com", Some(5)),
        Some("alic****@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email("alice@example.com", Some(6)),
        Some("****@example.com".to_owned())
    );
    for email in ["", "invalid", "@example.com", "alice@", "a@b@example.com"] {
        assert_eq!(mask::mask_email(email, None), None);
    }
    assert_eq!(mask::mask_email("alice@example.com", Some(0)), None);
}

#[test]
fn mask_email_with_parts_prevents_overlap_and_handles_unicode() {
    assert_eq!(
        axutils_text::mask_email_with_parts("甲@example.com", 1, 1, "***"),
        Some("***@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email_with_parts("甲乙@example.com", 1, 1, "***"),
        Some("***@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email_with_parts("甲乙丙@example.com", 1, 1, "***"),
        Some("甲***丙@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email_with_parts("甲乙丙丁@example.com", 1, 1, "***"),
        Some("甲***丁@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email_with_parts("甲乙丙丁戊@example.com", 2, 2, "**"),
        Some("甲乙**丁戊@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email_with_parts("甲乙丙丁@example.com", 2, 2, "**"),
        Some("**@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email_with_parts("😀😃😄😁@example.com", 1, 1, "***"),
        Some("😀***😁@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email_with_parts("alice@example.com", 0, 0, "***"),
        Some("***@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email_with_parts("ab@example.com", 1, 0, "***"),
        Some("a***@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email_with_parts("ab@example.com", 0, 1, "***"),
        Some("***b@example.com".to_owned())
    );
    assert_eq!(
        mask::mask_email_with_parts("alice@example.com", usize::MAX, usize::MAX, "***"),
        Some("***@example.com".to_owned())
    );

    for invalid in ["", "invalid", "@example.com", "alice@", "a@b@example.com"] {
        assert_eq!(mask::mask_email_with_parts(invalid, 1, 1, "***"), None);
    }
}

#[test]
fn validate_uuid_hyphenated_nul_and_nonblank() {
    for valid in [
        "550e8400-e29b-41d4-a716-446655440000",
        "550E8400-E29B-41D4-A716-446655440000",
        "550e8400-E29B-41d4-A716-4466554400aF",
        "00000000-0000-0000-0000-000000000000",
    ] {
        assert!(
            axutils_text::is_uuid_hyphenated(valid),
            "expected valid UUID: {valid}"
        );
        assert!(validate::is_uuid_hyphenated(valid));
    }

    for invalid in [
        "",
        "550e8400e29b41d4a716446655440000",
        "urn:uuid:550e8400-e29b-41d4-a716-446655440000",
        "{550e8400-e29b-41d4-a716-446655440000}",
        "550e8400-e29b-41d4-a716-44665544000",
        "550e8400-e29b-41d4-a716-4466554400000",
        "550e8400-e29b-41d4-a716-44665544000g",
        "550e8400_e29b-41d4-a716-446655440000",
        " 550e8400-e29b-41d4-a716-446655440000",
        "550e8400-e29b-41d4-a716-446655440000 ",
    ] {
        assert!(
            !validate::is_uuid_hyphenated(invalid),
            "expected invalid UUID: {invalid:?}"
        );
    }

    assert!(!axutils_text::has_nul(""));
    assert!(!validate::has_nul("normal 文本"));
    assert!(validate::has_nul("\0"));
    assert!(validate::has_nul("\0lead"));
    assert!(validate::has_nul("mid\0dle"));
    assert!(validate::has_nul("trail\0"));

    assert!(axutils_text::is_nonblank_no_nul("a"));
    assert!(validate::is_nonblank_no_nul("  hello  "));
    assert!(validate::is_nonblank_no_nul("中文"));
    for invalid in ["", " ", " \t\r\n", "\u{00A0}\u{2003}", "a\0b", "\0", " \0 "] {
        assert!(
            !validate::is_nonblank_no_nul(invalid),
            "expected nonblank_no_nul false: {invalid:?}"
        );
    }
}

#[test]
fn validate_email_strict_and_phone_cn() {
    for valid in [
        "user@example.com",
        "first.last+tag@example.co.uk",
        "a1@sub.example.cn",
        "name_1@example.travel",
        "用户@example.com",
    ] {
        assert!(validate::is_email(valid), "expected valid: {valid}");
    }

    for invalid in [
        "",
        "user@example",
        "user @example.com",
        "user\u{00A0}@example.com",
        "user\u{2003}@example.com",
        "user@example\u{3000}.com",
        "@example.com",
        "user@example..com",
        ".user@example.com",
        "user.@example.com",
        "user..name@example.com",
        "a@b@example.com",
    ] {
        assert!(
            !validate::is_email(invalid),
            "expected invalid: {invalid:?}"
        );
    }

    for valid in [
        "user@example.com",
        "first.last+tag@example.co.uk",
        "customer/department=shipping@example.com",
        "user@sub.example.xn--fiqs8s",
        "user@sub.example.Xn--FiQs8S",
    ] {
        assert!(validate::is_email_strict(valid), "strict valid: {valid}");
    }

    for invalid in [
        "",
        "user@example",
        "user @example.com",
        "user@example..com",
        ".user@example.com",
        "user.@example.com",
        "user..name@example.com",
        "\"user\"@example.com",
        "user@-example.com",
        "user@example-.com",
        "user@exam_ple.com",
        "user@example.c",
        "user@example.123",
        "用户@example.com",
        "user@example.com\n",
        "user\n@example.com",
        "a@b@example.com",
    ] {
        assert!(
            !validate::is_email_strict(invalid),
            "strict invalid: {invalid:?}"
        );
    }

    let max_domain = format!(
        "{}.{}.{}.com",
        "b".repeat(61),
        "c".repeat(61),
        "d".repeat(61)
    );
    let max_email = format!("{}@{max_domain}", "a".repeat(64));
    assert_eq!(max_email.len(), 254);
    assert!(validate::is_email_strict(&max_email));
    assert!(!validate::is_email_strict(&format!(
        "{}@example.com",
        "a".repeat(65)
    )));
    assert!(!validate::is_email_strict(&format!(
        "user@{}.com",
        "a".repeat(64)
    )));

    for byte in 0u8..=127 {
        let ch = byte as char;
        let addr = format!("a{ch}b@example.com");
        let expected = ch.is_ascii_alphanumeric()
            || matches!(
                ch,
                '!' | '#'
                    | '$'
                    | '%'
                    | '&'
                    | '\''
                    | '*'
                    | '+'
                    | '-'
                    | '/'
                    | '='
                    | '?'
                    | '^'
                    | '_'
                    | '`'
                    | '{'
                    | '|'
                    | '}'
                    | '~'
                    | '.'
            );
        assert_eq!(validate::is_email_strict(&addr), expected, "byte {byte:#x}");
    }

    for valid in ["13812345678", "15000000000", "16612345678", "19900000000"] {
        assert!(validate::is_phone_cn(valid));
    }
    for invalid in [
        "",
        "12812345678",
        "1381234567",
        "138123456789",
        "1381234567a",
        "+8613812345678",
        "138 1234 5678",
        "13812345678\n",
    ] {
        assert!(!validate::is_phone_cn(invalid));
    }
}

#[cfg(feature = "phone")]
#[test]
fn validate_international_phone_with_stack_buffer() {
    for valid in ["+8613812345678", "+447911123456", "+919876543210"] {
        assert!(validate::is_phone(valid), "expected valid: {valid}");
    }
    for invalid in [
        "",
        "+",
        "+1234567890123456",
        "13812345678",
        "+861381234567",
        "+8612812345678",
        "+86 13812345678",
        "+999123456789",
        "+86138123456789",
        "+441234567890",
        "+4407911123456",
        "+14155552671",
    ] {
        assert!(!validate::is_phone(invalid), "expected invalid: {invalid}");
    }
}

#[cfg(feature = "template-strfmt")]
#[test]
fn template_strfmt_flat_fast_path_and_nested_json_fallback() {
    use std::collections::HashMap;

    use axutils_text::template::{self, TemplateEngine, TemplateError};
    use serde::ser::Error as _;
    use serde::{Serialize, Serializer};

    #[derive(Serialize)]
    struct Nested<'a> {
        city: &'a str,
    }

    #[derive(Serialize)]
    enum Status {
        Active,
        Tagged(i32, &'static str),
        Detail { code: u8 },
    }

    #[derive(Serialize)]
    struct Context<'a> {
        name: &'a str,
        age: i32,
        big_u: u64,
        tiny_i: i8,
        flag: bool,
        ratio: f64,
        ch: char,
        empty: Option<&'a str>,
        present: Option<i16>,
        tags: [&'a str; 2],
        nested: Nested<'a>,
        status: Status,
        tagged: Status,
        detail: Status,
        raw: &'a [u8],
    }

    let context = Context {
        name: "小王",
        age: 18,
        big_u: 42,
        tiny_i: -5,
        flag: true,
        ratio: 1.5,
        ch: 'Z',
        empty: None,
        present: Some(7),
        tags: ["rust", "模板"],
        nested: Nested { city: "杭州" },
        status: Status::Active,
        tagged: Status::Tagged(1, "ok"),
        detail: Status::Detail { code: 9 },
        raw: &[1, 2],
    };

    let rendered = template::render(
        "{name}|{age}|{big_u}|{tiny_i}|{flag}|{ratio}|{ch}|{empty}|{present}|{tags}|{nested}|{status}|{tagged}|{detail}|{raw}",
        &context,
        TemplateEngine::Strfmt,
    )
    .unwrap();
    assert_eq!(
        rendered,
        "小王|18|42|-5|true|1.5|Z|null|7|[\"rust\",\"模板\"]|{\"city\":\"杭州\"}|Active|{\"Tagged\":[1,\"ok\"]}|{\"Detail\":{\"code\":9}}|[1,2]"
    );

    let map = HashMap::from([("name", "小王")]);
    assert_eq!(
        template::render("{{{name}}}", &map, TemplateEngine::Strfmt).unwrap(),
        "{小王}"
    );

    assert_eq!(
        template::render_or_default("", &map, "失败", TemplateEngine::Strfmt),
        ""
    );
    assert_eq!(
        template::render_or_default("{missing}", &map, "匿名", TemplateEngine::Strfmt),
        "匿名"
    );

    let missing_err = template::render("{missing}", &map, TemplateEngine::Strfmt).unwrap_err();
    assert_eq!(missing_err, TemplateError::UndefinedVariable);
    assert_eq!(missing_err.error_code(), "template_undefined_variable");
    assert_eq!(missing_err.category(), ErrorCategory::InvalidInput);
    assert!(missing_err.source().is_none());

    let syntax_err = template::render("{name", &map, TemplateEngine::Strfmt).unwrap_err();
    assert_eq!(syntax_err, TemplateError::Syntax);
    assert_eq!(syntax_err.error_code(), "template_syntax");

    let scalar_err = template::render("{name}", &42, TemplateEngine::Strfmt).unwrap_err();
    assert_eq!(scalar_err, TemplateError::ContextSerialization);
    assert_eq!(scalar_err.error_code(), "template_context_serialization");

    #[derive(Serialize)]
    struct BadFloat {
        v: f64,
    }
    assert_eq!(
        template::render("{v}", &BadFloat { v: f64::NAN }, TemplateEngine::Strfmt).unwrap_err(),
        TemplateError::ContextSerialization
    );

    struct Failing;
    impl Serialize for Failing {
        fn serialize<S: Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(S::Error::custom("SECRET_SENSITIVE_DETAIL"))
        }
    }
    let fail_err = template::render("{name}", &Failing, TemplateEngine::Strfmt).unwrap_err();
    assert_eq!(fail_err, TemplateError::ContextSerialization);
    assert!(!format!("{fail_err}").contains("SECRET_SENSITIVE_DETAIL"));
    assert!(!format!("{fail_err:?}").contains("SECRET_SENSITIVE_DETAIL"));

    // 覆盖 FlatMapSerializer 拒绝非对象顶层类型、MapKeySerializer 全标量/拒绝分支与 TopLevelValueSerializer 全原语。
    #[derive(Serialize)]
    struct UnitStruct;
    #[derive(Serialize, Eq, PartialEq, Hash)]
    struct NewtypeWrap<T>(T);
    #[derive(Serialize)]
    struct TupleStruct(i32, &'static str);
    #[derive(Serialize)]
    struct AllPrimitives {
        i8_v: i8,
        i16_v: i16,
        i32_v: i32,
        i64_v: i64,
        i128_v: i128,
        u8_v: u8,
        u16_v: u16,
        u32_v: u32,
        u64_v: u64,
        u128_v: u128,
        f32_v: f32,
        unit_v: (),
        unit_struct_v: UnitStruct,
        nt_v: NewtypeWrap<i32>,
        nv_enum: Status,
        tuple_v: (i32, i32),
        ts_v: TupleStruct,
        map_v: HashMap<&'static str, i32>,
    }
    #[derive(Serialize)]
    enum StatusExt {
        Newtype(i32),
    }
    let all_prim = AllPrimitives {
        i8_v: -1,
        i16_v: -2,
        i32_v: -3,
        i64_v: -4,
        i128_v: -5,
        u8_v: 1,
        u16_v: 2,
        u32_v: 3,
        u64_v: 4,
        u128_v: 5,
        f32_v: 2.5,
        unit_v: (),
        unit_struct_v: UnitStruct,
        nt_v: NewtypeWrap(99),
        nv_enum: Status::Active,
        tuple_v: (10, 20),
        ts_v: TupleStruct(7, "s"),
        map_v: HashMap::from([("k", 1)]),
    };
    let prim_out = template::render(
        "{i8_v}|{i16_v}|{i32_v}|{i64_v}|{i128_v}|{u8_v}|{u16_v}|{u32_v}|{u64_v}|{u128_v}|{f32_v}|{unit_v}|{unit_struct_v}|{nt_v}|{nv_enum}|{tuple_v}|{ts_v}|{map_v}",
        &all_prim,
        TemplateEngine::Strfmt,
    )
    .unwrap();
    assert_eq!(
        prim_out,
        "-1|-2|-3|-4|-5|1|2|3|4|5|2.5|null|null|99|Active|[10,20]|[7,\"s\"]|{\"k\":1}"
    );
    assert_eq!(
        template::render(
            "{x}",
            &HashMap::from([("x", StatusExt::Newtype(8))]),
            TemplateEngine::Strfmt
        )
        .unwrap(),
        "{\"Newtype\":8}"
    );
    assert_eq!(
        template::render(
            "{x}",
            &HashMap::from([("x", f32::INFINITY)]),
            TemplateEngine::Strfmt
        )
        .unwrap_err(),
        TemplateError::ContextSerialization
    );

    // 验证顶层 Option/Newtype 包装对象可通过，非对象类型全部拒绝。
    assert_eq!(
        template::render("{name}", &Some(&map), TemplateEngine::Strfmt).unwrap(),
        "小王"
    );
    assert_eq!(
        template::render("{name}", &NewtypeWrap(&map), TemplateEngine::Strfmt).unwrap(),
        "小王"
    );

    macro_rules! assert_top_rejected {
        ($($val:expr),+ $(,)?) => {
            $(
                assert_eq!(
                    template::render("{x}", &$val, TemplateEngine::Strfmt).unwrap_err(),
                    TemplateError::ContextSerialization
                );
            )+
        };
    }
    assert_top_rejected!(
        true,
        1_i8,
        1_i16,
        1_i32,
        1_i64,
        1_i128,
        1_u8,
        1_u16,
        1_u32,
        1_u64,
        1_u128,
        1.0_f32,
        1.0_f64,
        'a',
        "str",
        &b"bytes"[..],
        Option::<i32>::None,
        (),
        UnitStruct,
        Status::Active,
        StatusExt::Newtype(1),
        vec![1, 2],
        (1, 2),
        TupleStruct(1, "a"),
        Status::Tagged(1, "a"),
        Status::Detail { code: 1 }
    );

    // 验证 MapKeySerializer 接受整数/字符/Option/unit_variant/newtype_struct 键，并拒绝非法键。
    macro_rules! assert_map_key_ok {
        ($($key:expr => $expected:expr),+ $(,)?) => {
            $(
                let m = HashMap::from([($key, "ok")]);
                let tpl = format!("{{{}}}", $expected);
                assert_eq!(template::render(&tpl, &m, TemplateEngine::Strfmt).unwrap(), "ok");
            )+
        };
    }
    assert_map_key_ok!(
        1_i8 => "1",
        -2_i16 => "-2",
        -3_i32 => "-3",
        -4_i64 => "-4",
        -5_i128 => "-5",
        1_u8 => "1",
        2_u16 => "2",
        3_u32 => "3",
        4_u64 => "4",
        5_u128 => "5",
        'c' => "c",
        Some("opt") => "opt",
        NewtypeWrap("nw") => "nw",
    );
    #[derive(Serialize, Eq, PartialEq, Hash)]
    enum KeyEnum {
        Alpha,
        Beta(i32),
        Pair(i32, i32),
        Obj { a: i32 },
    }
    assert_eq!(
        template::render(
            "{Alpha}",
            &HashMap::from([(KeyEnum::Alpha, "ok")]),
            TemplateEngine::Strfmt
        )
        .unwrap(),
        "ok"
    );

    struct AnyKeyMap<K>(K);
    impl<K: Serialize> Serialize for AnyKeyMap<K> {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeMap;
            let mut m = s.serialize_map(Some(1))?;
            m.serialize_entry(&self.0, "v")?;
            m.end()
        }
    }
    macro_rules! assert_map_key_err {
        ($($key:expr),+ $(,)?) => {
            $(
                assert_eq!(
                    template::render("{k}", &AnyKeyMap($key), TemplateEngine::Strfmt).unwrap_err(),
                    TemplateError::ContextSerialization
                );
            )+
        };
    }
    assert_map_key_err!(
        true,
        1.0_f32,
        1.0_f64,
        &b"b"[..],
        Option::<i32>::None,
        (),
        UnitStruct,
        KeyEnum::Beta(1),
        vec![1],
        (1, 2),
        TupleStruct(1, "a"),
        KeyEnum::Pair(1, 2),
        HashMap::from([("a", 1)]),
        Nested { city: "x" },
        KeyEnum::Obj { a: 1 }
    );

    // 回归测试：嵌套映射整数键应序列化为合法 JSON 字符串键，非法嵌套键应返回 ContextSerialization。
    #[derive(Serialize)]
    struct NestedIntKey {
        items: HashMap<i32, &'static str>,
    }
    assert_eq!(
        template::render(
            "{items}",
            &NestedIntKey {
                items: HashMap::from([(1, "ok")]),
            },
            TemplateEngine::Strfmt,
        )
        .unwrap(),
        "{\"1\":\"ok\"}"
    );
    #[derive(Serialize)]
    struct NestedInvalidKey {
        bad: AnyKeyMap<bool>,
    }
    assert_eq!(
        template::render(
            "{bad}",
            &NestedInvalidKey {
                bad: AnyKeyMap(true),
            },
            TemplateEngine::Strfmt,
        )
        .unwrap_err(),
        TemplateError::ContextSerialization
    );
}

#[cfg(feature = "template-minijinja")]
#[test]
fn template_minijinja_rendering_and_strict_errors() {
    use axutils_text::template::{self, TemplateEngine, TemplateError};
    use serde::Serialize;

    #[derive(Serialize)]
    struct Profile<'a> {
        city: &'a str,
    }
    #[derive(Serialize)]
    struct User<'a> {
        name: &'a str,
        profile: Profile<'a>,
        tags: [&'a str; 2],
        enabled: bool,
        optional: Option<&'a str>,
        literal: &'a str,
    }

    let user = User {
        name: "小王",
        profile: Profile { city: "杭州" },
        tags: ["Rust", "模板"],
        enabled: true,
        optional: None,
        literal: "{{ secret }}",
    };

    assert_eq!(
        template::render(
            "你好，{{ name }}（{{ profile.city }}）{% for tag in tags %}[{{ tag }}]{% endfor %}|{{ enabled }}|{{ literal }}",
            &user,
            TemplateEngine::MiniJinja,
        )
        .unwrap(),
        "你好，小王（杭州）[Rust][模板]|True|{{ secret }}"
    );
    assert_eq!(
        template::render(
            "{% if false %}x{% endif %}",
            &user,
            TemplateEngine::MiniJinja,
        )
        .unwrap(),
        ""
    );
    assert_eq!(
        template::render_or_default("{{ missing }}", &user, "匿名", TemplateEngine::MiniJinja),
        "匿名"
    );

    let undef = template::render("{{ missing }}", &user, TemplateEngine::MiniJinja).unwrap_err();
    assert_eq!(undef, TemplateError::UndefinedVariable);

    let syntax = template::render("{% if %}", &user, TemplateEngine::MiniJinja).unwrap_err();
    assert_eq!(syntax, TemplateError::Syntax);

    let render_err = template::render("{{ 1 / 0 }}", &(), TemplateEngine::MiniJinja).unwrap_err();
    assert_eq!(render_err, TemplateError::Render);
    assert_eq!(render_err.error_code(), "template_render");
    assert!(render_err.source().is_none());
}

#[cfg(feature = "rand")]
#[test]
fn random_strings_and_ranges() {
    use axutils_text::random::{self, LetterCase};

    let digits = random::numeric_string(64).unwrap();
    assert_eq!(digits.len(), 64);
    assert!(digits.bytes().all(|b| b.is_ascii_digit()));

    let lower = random::alphabetic_string(64, LetterCase::Lower).unwrap();
    assert!(lower.bytes().all(|b| b.is_ascii_lowercase()));

    let upper = random::alphabetic_string(64, LetterCase::Upper).unwrap();
    assert!(upper.bytes().all(|b| b.is_ascii_uppercase()));

    let mixed = random::alphabetic_string(64, LetterCase::Mixed).unwrap();
    assert!(mixed.bytes().all(|b| b.is_ascii_alphabetic()));

    let alnum = random::alphanumeric_string(64).unwrap();
    assert!(alnum.bytes().all(|b| b.is_ascii_alphanumeric()));

    assert_eq!(random::numeric_string(0).unwrap(), "");
    assert!(random::numeric_string(usize::MAX).is_err());

    for _ in 0..32 {
        assert!((-10..=10).contains(&random::integer(-10..=10).unwrap()));
        assert!((-10.0..=10.0).contains(&random::float(-10.0..=10.0).unwrap()));
    }
    assert_eq!(random::integer(42..=42), Ok(42));
    assert_eq!(random::float(2.5..=2.5), Ok(2.5));

    let (rev_start, rev_end) = (10, 1);
    let bad_int = random::integer(rev_start..=rev_end).unwrap_err();
    assert_eq!(bad_int, TextError::InvalidRandomRange);
    assert_text_error_meta(&bad_int, "text_invalid_random_range");

    let non_finite = random::float(f64::NAN..=1.0).unwrap_err();
    assert_eq!(non_finite, TextError::NonFiniteFloatRange);
    assert_text_error_meta(&non_finite, "text_non_finite_float_range");

    assert_eq!(
        random::float(0.0..=f64::INFINITY).unwrap_err(),
        TextError::NonFiniteFloatRange
    );
    assert_eq!(
        random::float(f64::MIN..=f64::MAX).unwrap_err(),
        TextError::InvalidRandomRange
    );
}

proptest! {
    #[test]
    fn is_email_rejects_any_unicode_whitespace(ws in any::<char>().prop_filter("must be whitespace", |c| c.is_whitespace())) {
        let local_ws = format!("user{ws}@example.com");
        let domain_ws = format!("user@exam{ws}ple.com");
        prop_assert!(!validate::is_email(&local_ws));
        prop_assert!(!validate::is_email(&domain_ws));
    }

    #[test]
    fn mask_preserves_utf8_and_char_boundaries(
        text in "\\PC{1,40}",
        replacement in "\\PC{0,6}",
        a in 0usize..40,
        b in 0usize..40,
    ) {
        let char_len = text.chars().count();
        let start = a.min(b);
        let end = a.max(b);
        let result = mask::mask(&text, &[(start, end)], Some(&replacement));
        if start < end && end <= char_len {
            let masked = result.expect("valid range must succeed");
            let expected_len = char_len - (end - start) + replacement.chars().count();
            prop_assert_eq!(masked.chars().count(), expected_len);
        } else {
            prop_assert!(result.is_none());
        }
    }
}

#[test]
fn format_truncate_chars_mask_keep_ends_and_cn_id_card() {
    use std::borrow::Cow;

    // truncate_chars：未超限零拷贝，超限按 Unicode 标量安全截断。
    assert!(matches!(
        format::truncate_chars("你好世界", 4, "..."),
        Cow::Borrowed("你好世界")
    ));
    assert_eq!(format::truncate_chars("你好世界", 2, "..."), "你好...");
    assert_eq!(format::truncate_chars("hello", 0, "…"), "…");
    assert_eq!(format::truncate_chars("", 0, "..."), "");

    // mask_keep_ends：防重叠、支持默认占位符与多字节中文。
    assert_eq!(
        mask::mask_keep_ends("13812345678", 3, 4, None),
        Some("138****5678".to_owned())
    );
    assert_eq!(
        mask::mask_keep_ends("张小三", 1, 1, Some("*")),
        Some("张*三".to_owned())
    );
    assert_eq!(
        mask::mask_keep_ends("张三", 1, 1, Some("*")),
        Some("*".to_owned())
    );
    assert_eq!(
        mask::mask_keep_ends("13812345678", 0, 4, Some("***")),
        Some("***5678".to_owned())
    );
    assert_eq!(
        mask::mask_keep_ends("13812345678", 3, 0, Some("***")),
        Some("138***".to_owned())
    );
    assert_eq!(mask::mask_keep_ends("", 1, 1, None), Some(String::new()));

    // is_id_card_cn：合法、大小写 X、闰年与常见非法输入。
    assert!(validate::is_id_card_cn("11010519491231002X"));
    assert!(validate::is_id_card_cn("11010519491231002x"));
    assert!(validate::is_id_card_cn("110105200002290021"));
    for invalid in [
        "",
        "11010519491231002",
        "11010519491231002X0",
        "01010519491231002X",
        "110105194912310021",
        "11010520230229002X",
        "11010518991231002X",
        "11010519491331002X",
        "11010519491200002X",
        "1101051949123100AX",
    ] {
        assert!(!validate::is_id_card_cn(invalid), "should reject {invalid}");
    }
}
