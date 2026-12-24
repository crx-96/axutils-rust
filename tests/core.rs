//! 核心纯逻辑与基础工具集成测试（收敛自 `convert`、`format`、`tree`、`concurrency`）。

mod convert {
    #[cfg(any(feature = "ryu", feature = "zmij"))]
    use axutils::convert::FloatFormat;
    use axutils::utils::ConvertUtils;

    #[test]
    fn convert_utils_is_available_from_the_utils_module() {
        let _: ConvertUtils = ConvertUtils;
    }

    #[cfg(feature = "itoa")]
    #[test]
    fn integer_conversion_uses_convert_domain_types() {
        use axutils::convert::{IntegerBuffer, IntegerValue};

        macro_rules! assert_round_trip {
            ($($type:ty => [$($value:expr),+ $(,)?]),+ $(,)?) => {
                $(
                    $(
                        let value: $type = $value;
                        let text = ConvertUtils::integer_to_string(value);
                        let parsed: $type = ConvertUtils::string_to_integer(&text).unwrap();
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

        let mut borrowed_buffer = IntegerBuffer::new();
        assert_eq!(
            ConvertUtils::integer_to_str(i128::MIN, &mut borrowed_buffer),
            "-170141183460469231731687303715884105728"
        );

        let mut output = String::from("prefix:");
        ConvertUtils::append_integer(&mut output, u64::MAX);
        assert_eq!(output, format!("prefix:{}", u64::MAX));

        let mut first_buffer = IntegerBuffer::new();
        let mut second_buffer = IntegerBuffer::new();
        assert_eq!(
            <i32 as IntegerValue>::format_into(1, &mut first_buffer),
            "1"
        );
        assert_eq!(
            <i32 as IntegerValue>::format_into(2, &mut second_buffer),
            "2"
        );
        let _ = <u8 as IntegerValue>::format_into;
        assert!(ConvertUtils::string_to_integer::<u8>("").is_err());
        assert!(ConvertUtils::string_to_integer::<u8>("-1").is_err());
        assert!(ConvertUtils::string_to_integer::<i8>("-129").is_err());
        assert!(ConvertUtils::string_to_integer::<u8>("256").is_err());
        assert!(ConvertUtils::string_to_integer::<i32>(" 1").is_err());
    }

    #[cfg(any(feature = "ryu", feature = "zmij"))]
    #[allow(clippy::vec_init_then_push)]
    fn float_formats() -> Vec<FloatFormat> {
        let mut formats = Vec::new();
        #[cfg(feature = "ryu")]
        formats.push(FloatFormat::Ryu);
        #[cfg(feature = "zmij")]
        formats.push(FloatFormat::Zmij);
        formats
    }

    #[cfg(any(feature = "ryu", feature = "zmij"))]
    #[test]
    fn float_conversion_uses_one_common_api_for_each_enabled_backend() {
        use axutils::convert::{FloatBuffer, FloatValue};

        for format in float_formats() {
            for value in [0.0_f64, -0.0, 1.25, -123.5, 1.0e-30, 1.0e30] {
                let text = ConvertUtils::float_to_string(value, format);
                let parsed: f64 = ConvertUtils::string_to_float(&text).unwrap();
                assert_eq!(parsed.to_bits(), value.to_bits(), "backend text: {text}");

                let mut output = String::with_capacity(32);
                ConvertUtils::append_float(&mut output, value, format);
                assert_eq!(output, text);
            }

            for value in [f32::MIN_POSITIVE, f32::MAX, -f32::MAX] {
                let text = ConvertUtils::float_to_string(value, format);
                let parsed: f32 = ConvertUtils::string_to_float(&text).unwrap();
                assert_eq!(parsed.to_bits(), value.to_bits(), "backend text: {text}");
            }

            for value in [f64::MIN_POSITIVE, f64::MAX, -f64::MAX] {
                let text = ConvertUtils::float_to_string(value, format);
                let parsed: f64 = ConvertUtils::string_to_float(&text).unwrap();
                assert_eq!(parsed.to_bits(), value.to_bits(), "backend text: {text}");
            }

            for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                let text = ConvertUtils::float_to_string(value, format);
                let parsed: f64 = ConvertUtils::string_to_float(&text).unwrap();
                if value.is_nan() {
                    assert!(parsed.is_nan(), "backend text: {text}");
                } else {
                    assert_eq!(parsed, value, "backend text: {text}");
                }
            }
            assert_eq!(ConvertUtils::float_to_string(-0.0_f64, format), "-0.0");

            let mut borrowed = FloatBuffer::new(format);
            assert_eq!(ConvertUtils::float_to_str(2.5_f32, &mut borrowed), "2.5");
            assert_eq!(<f64 as FloatValue>::format_into(2.5, &mut borrowed), "2.5");
        }

        let text = ConvertUtils::float_to_string(1.25_f64, {
            #[cfg(feature = "ryu")]
            {
                FloatFormat::Ryu
            }
            #[cfg(all(not(feature = "ryu"), feature = "zmij"))]
            {
                FloatFormat::Zmij
            }
        });
        assert_eq!(text, "1.25");
        assert!(ConvertUtils::string_to_float::<f64>("").is_err());
        assert!(ConvertUtils::string_to_float::<f64>(" 1.0").is_err());
        assert!(ConvertUtils::string_to_float::<f64>("1.0 ").is_err());
        assert_eq!(
            ConvertUtils::string_to_float::<f64>("1e9999").unwrap(),
            f64::INFINITY
        );
        assert_eq!(
            ConvertUtils::string_to_float::<f64>("1e-9999").unwrap(),
            0.0
        );
    }

    #[cfg(feature = "uuid")]
    #[test]
    fn uuid_conversion_uses_convert_domain_types_and_documented_input_forms() {
        use axutils::convert::UuidBuffer;

        const CANONICAL: &str = "550e8400-e29b-41d4-a716-446655440000";
        let uuid = ConvertUtils::string_to_uuid(CANONICAL).unwrap();

        let mut buffer = UuidBuffer::default();
        assert_eq!(ConvertUtils::uuid_to_str(&uuid, &mut buffer), CANONICAL);

        let mut output = String::from("id=");
        ConvertUtils::append_uuid(&mut output, &uuid);
        assert_eq!(output, format!("id={CANONICAL}"));
        assert_eq!(ConvertUtils::uuid_to_string(&uuid), CANONICAL);

        for input in [
            CANONICAL,
            "550e8400e29b41d4a716446655440000",
            "urn:uuid:550e8400-e29b-41d4-a716-446655440000",
            "{550e8400-e29b-41d4-a716-446655440000}",
            "550E8400-E29B-41D4-A716-446655440000",
        ] {
            assert_eq!(ConvertUtils::string_to_uuid(input).unwrap(), uuid);
        }
        for input in [
            "",
            "550e8400-e29b-41d4-a716-44665544000",
            "550e8400-e29b-41d4-a716-44665544000g",
            "550e8400_e29b-41d4-a716-446655440000",
            " 550e8400-e29b-41d4-a716-446655440000",
        ] {
            assert!(ConvertUtils::string_to_uuid(input).is_err());
        }

        let _: UuidBuffer = UuidBuffer::new();
    }
}

mod format {
    use axutils::utils::FormatUtils;

    #[test]
    fn html_escaping_preserves_unicode_and_escapes_all_special_characters() {
        assert_eq!(
            FormatUtils::escape_html("中文🙂<&>\"' e\u{301}"),
            "中文🙂&lt;&amp;&gt;&quot;&#39; e\u{301}",
        );
        assert_eq!(FormatUtils::escape_html(""), "");
        assert_eq!(FormatUtils::escape_html("普通文字🙂"), "普通文字🙂");
    }

    #[test]
    fn html_escaping_treats_existing_entities_as_input_text() {
        assert_eq!(FormatUtils::escape_html("&lt;&"), "&amp;lt;&amp;");
    }

    #[test]
    fn replacements_preserve_unknown_markers_and_unregistered_braces() {
        assert_eq!(
            FormatUtils::replace_placeholders(
                "样式 { color: red } {a}/{b}/{a}/{unknown} 🙂",
                &[("{a}", "{b}"), ("{b}", "完成"), ("", "忽略")],
            ),
            "样式 { color: red } {b}/完成/{b}/{unknown} 🙂",
        );
    }

    #[test]
    fn replacements_ignore_empty_markers_and_handle_empty_inputs() {
        assert_eq!(
            FormatUtils::replace_placeholders("原文", &[("", "忽略")]),
            "原文"
        );
        assert_eq!(FormatUtils::replace_placeholders("", &[("x", "y")]), "");
        assert_eq!(FormatUtils::replace_placeholders("{a}", &[]), "{a}");
        assert_eq!(
            FormatUtils::replace_placeholders("删除{a}保留", &[("{a}", "")]),
            "删除保留",
        );
    }

    #[test]
    fn replacements_prioritize_earliest_position_before_table_order() {
        assert_eq!(
            FormatUtils::replace_placeholders("甲乙丙丁", &[("丙丁", "后"), ("甲乙", "先")]),
            "先后",
        );
    }

    #[test]
    fn duplicate_and_overlapping_markers_follow_table_order_at_same_position() {
        assert_eq!(
            FormatUtils::replace_placeholders(
                "abcabc",
                &[("ab", "短"), ("abc", "长"), ("ab", "重复")]
            ),
            "短c短c",
        );
        assert_eq!(
            FormatUtils::replace_placeholders("abcabc", &[("abc", "长"), ("ab", "短")]),
            "长长",
        );
        assert_eq!(
            FormatUtils::replace_placeholders("ababa", &[("aba", "X"), ("bab", "Y")]),
            "Xba",
        );
    }

    #[test]
    fn replacements_support_borrowed_unicode_markers_and_values() {
        let marker = String::from("名字🙂");
        let value = String::from("李雷");
        assert_eq!(
            FormatUtils::replace_placeholders(
                "你好，名字🙂！",
                &[(marker.as_str(), value.as_str())]
            ),
            "你好，李雷！",
        );
    }

    #[test]
    fn replacement_values_are_neither_reexpanded_nor_escaped() {
        assert_eq!(
            FormatUtils::replace_placeholders("{a}{b}", &[("{a}", "{b}<>&\"'"), ("{b}", "完成")]),
            "{b}<>&\"'完成",
        );
    }
}

mod tree {
    use axutils::tree::{self, TreeBuildError, TreeNode};

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Record {
        id: u32,
        parent: Option<u32>,
        order: i16,
    }

    fn record(id: u32, parent: Option<u32>, order: i16) -> Record {
        Record { id, parent, order }
    }

    fn forest(records: Vec<Record>, depth: usize) -> Result<Vec<TreeNode<Record>>, TreeBuildError> {
        tree::build_forest(
            records,
            depth,
            |row| row.id,
            |row| row.parent,
            |row| row.order,
        )
    }

    #[test]
    fn roots_and_children_sort_by_order_then_id_independent_of_input() {
        let records = vec![
            record(30, Some(10), 2),
            record(20, None, 0),
            record(40, Some(10), -1),
            record(11, Some(10), 2),
            record(10, None, 0),
            record(50, None, -1),
        ];
        let expected = forest(records.clone(), 2).unwrap();
        let reversed = forest(records.into_iter().rev().collect(), 2).unwrap();
        assert_eq!(expected, reversed);
        assert_eq!(
            expected.iter().map(|node| node.item.id).collect::<Vec<_>>(),
            [50, 10, 20]
        );
        assert_eq!(
            expected[1]
                .children
                .iter()
                .map(|node| node.item.id)
                .collect::<Vec<_>>(),
            [40, 11, 30]
        );
    }

    #[test]
    fn empty_input_accepts_zero_depth_without_reading_metadata() {
        let result = tree::build_forest::<(), u32, i16>(
            vec![],
            0,
            |_| panic!("不应提取空输入"),
            |_| panic!("不应提取空输入"),
            |_| panic!("不应提取空输入"),
        );
        assert_eq!(result.unwrap(), []);
        assert!(forest(vec![], usize::MAX).unwrap().is_empty());
    }

    #[test]
    fn nonempty_input_rejects_zero_depth_before_reading_metadata() {
        let result = tree::build_forest::<(), u32, i16>(
            vec![()],
            0,
            |_| panic!("零深度应先拒绝"),
            |_| panic!("零深度应先拒绝"),
            |_| panic!("零深度应先拒绝"),
        );
        assert_eq!(result.unwrap_err(), TreeBuildError::DepthExceeded);
    }

    #[test]
    fn rejects_duplicate_ids_even_when_relationships_differ() {
        assert_eq!(
            forest(vec![record(1, None, 0), record(1, Some(1), 1)], 8).unwrap_err(),
            TreeBuildError::DuplicateId
        );
    }

    #[test]
    fn rejects_missing_parent_even_beside_valid_roots() {
        assert_eq!(
            forest(vec![record(1, None, 0), record(2, Some(3), 0)], 8).unwrap_err(),
            TreeBuildError::MissingParent
        );
    }

    #[test]
    fn rejects_self_loop_and_independent_cycles_without_dropping_nodes() {
        for records in [
            vec![record(1, Some(1), 0)],
            vec![record(1, Some(2), 0), record(2, Some(1), 0)],
            vec![
                record(1, None, 0),
                record(2, Some(3), 0),
                record(3, Some(2), 0),
                record(4, Some(3), 0),
            ],
        ] {
            assert_eq!(forest(records, 8).unwrap_err(), TreeBuildError::Cycle);
        }
    }

    #[test]
    fn root_depth_is_one_and_depth_limit_is_inclusive() {
        assert!(forest(vec![record(1, None, 0)], 1).is_ok());
        let records = vec![
            record(1, None, 0),
            record(2, Some(1), 0),
            record(3, Some(2), 0),
        ];
        assert_eq!(
            forest(records.clone(), 2).unwrap_err(),
            TreeBuildError::DepthExceeded
        );
        assert!(forest(records.clone(), 3).is_ok());
        assert!(forest(records, usize::MAX).is_ok());
    }

    #[test]
    fn identifiers_and_sort_values_need_no_clone_or_copy() {
        #[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
        struct Id(String);
        #[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
        struct Order(i16);

        let mut id_calls = 0;
        let mut parent_calls = 0;
        let mut order_calls = 0;
        let records = vec![("child", Some("root")), ("root", None)];
        let result = tree::build_forest(
            records,
            2,
            |row| {
                id_calls += 1;
                Id(row.0.to_owned())
            },
            |row| {
                parent_calls += 1;
                row.1.map(|value| Id(value.to_owned()))
            },
            |_| {
                order_calls += 1;
                Order(0)
            },
        )
        .unwrap();
        assert_eq!(result[0].item.0, "root");
        assert_eq!(result[0].children[0].item.0, "child");
        assert_eq!((id_calls, parent_calls, order_calls), (2, 2, 2));
    }

    #[test]
    fn map_preserves_sibling_order_and_calls_parent_after_children() {
        let root = forest(
            vec![
                record(1, None, 0),
                record(3, Some(1), 0),
                record(2, Some(1), 0),
                record(4, Some(2), 0),
            ],
            3,
        )
        .unwrap()
        .pop()
        .unwrap();
        let mut visited = Vec::new();
        let converted = root
            .try_map(|row, children: Vec<String>| {
                visited.push(row.id);
                Ok::<_, ()>(format!("{}[{}]", row.id, children.join(",")))
            })
            .unwrap();
        assert_eq!(visited, [4, 2, 3, 1]);
        assert_eq!(converted, "1[2[4[]],3[]]");
    }

    #[test]
    fn map_propagates_first_error_and_stops_before_later_siblings_and_parent() {
        let root = forest(
            vec![
                record(1, None, 0),
                record(2, Some(1), 0),
                record(3, Some(1), 0),
            ],
            2,
        )
        .unwrap()
        .pop()
        .unwrap();
        let mut visited = Vec::new();
        let expected = String::from("调用方的转换失败");
        let converted = root.try_map(|row, _: Vec<u32>| {
            visited.push(row.id);
            if row.id == 2 {
                Err(expected.clone())
            } else {
                Ok(row.id)
            }
        });
        assert_eq!(converted, Err(expected));
        assert_eq!(visited, [2]);
    }

    #[test]
    fn deep_chain_builds_and_converts_with_explicit_stacks() {
        const DEPTH: u32 = 4_096;
        let records = (1..=DEPTH)
            .rev()
            .map(|id| record(id, (id > 1).then_some(id - 1), 0))
            .collect();
        let root = forest(records, DEPTH as usize).unwrap().pop().unwrap();
        let count = root
            .try_map(|_, children: Vec<usize>| Ok::<_, ()>(1 + children.into_iter().sum::<usize>()))
            .unwrap();
        assert_eq!(count, DEPTH as usize);
    }
}

#[path = "concurrency"]
mod concurrency {
    mod keyed_admission;

    #[cfg(feature = "tokio")]
    mod cancellation;
}
