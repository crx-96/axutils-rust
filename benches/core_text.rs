//! 核心纯计算域热路径基准骨架（覆盖文本格式化、脱敏、路径规范化、树构建、并发准入及可选校验/转换/时间/配置）。

use std::hint::black_box;

use axutils::{
    concurrency::KeyedAdmission,
    tree,
    utils::{FormatUtils, PathUtils},
};
use criterion::{Criterion, criterion_group, criterion_main};

/// 基准（默认可用）：HTML 转义、占位符替换与脱敏热路径。
fn bench_format_text(c: &mut Criterion) {
    let html_sample = "Hello <world> & \"axutils\" 'benchmark' normal text repeated 1234567890";
    let template_sample = "Hello {user}, order {order_id} status is {status} at {region}!";
    let replacements = [
        ("{user}", "alice"),
        ("{order_id}", "ORD-2026-0001"),
        ("{status}", "confirmed"),
        ("{region}", "ap-east-1"),
    ];

    let mut group = c.benchmark_group("core/format");
    group.bench_function("escape_html", |b| {
        b.iter(|| black_box(FormatUtils::escape_html(black_box(html_sample))));
    });
    group.bench_function("replace_placeholders", |b| {
        b.iter(|| {
            black_box(FormatUtils::replace_placeholders(
                black_box(template_sample),
                black_box(&replacements),
            ))
        });
    });
    group.bench_function("mask_ascii", |b| {
        b.iter(|| {
            black_box(FormatUtils::mask(
                black_box("13812345678"),
                black_box(&[(3, 7)]),
                None,
            ))
        });
    });
    group.bench_function("mask_unicode", |b| {
        b.iter(|| {
            black_box(FormatUtils::mask(
                black_box("甲乙丙丁戊己庚辛壬癸"),
                black_box(&[(1, 3), (5, 8)]),
                Some("***"),
            ))
        });
    });
    group.finish();
}

/// 基准（默认可用）：路径拼接词法规范化、森林构建与按键准入。
fn bench_core_structures(c: &mut Criterion) {
    let mut group = c.benchmark_group("core/structures");

    group.bench_function("path_join_normalize", |b| {
        b.iter(|| {
            black_box(PathUtils::join(black_box([
                "workspace",
                "crates",
                "axutils",
                "..",
                ".",
                "src",
                "utils",
                "..",
                "lib.rs",
            ])))
        });
    });

    // 构造 256 个节点的 4 层平铺记录，验证 build_forest 索引、排序与建树开销。
    let records: Vec<(usize, Option<usize>, usize)> = (1..=256)
        .map(|id| {
            let parent = if id <= 4 { None } else { Some(id / 4) };
            (id, parent, id % 17)
        })
        .collect();
    group.bench_function("tree_build_forest_256", |b| {
        b.iter(|| {
            let forest = tree::build_forest(
                black_box(records.clone()),
                8,
                |row| row.0,
                |row| row.1,
                |row| row.2,
            )
            .expect("valid forest");
            black_box(forest)
        });
    });

    let admission = KeyedAdmission::new(64);
    group.bench_function("keyed_admission_enter_drop", |b| {
        b.iter(|| {
            let permit = admission
                .try_enter(black_box("order:2026:0001"))
                .expect("permit");
            black_box(permit)
        });
    });

    group.finish();
}

/// 基准（需 `regex`）：中国大陆手机号与严格 ASCII 邮箱格式校验。
#[cfg(feature = "regex")]
fn bench_regex_validation(c: &mut Criterion) {
    use axutils::utils::RegUtils;

    let mut group = c.benchmark_group("core/reg");
    group.bench_function("is_phone_cn", |b| {
        b.iter(|| black_box(RegUtils::is_phone_cn(black_box("13812345678"))));
    });
    group.bench_function("is_email_strict", |b| {
        b.iter(|| {
            black_box(RegUtils::is_email_strict(black_box(
                "first.last+tag@example.co.uk",
            )))
        });
    });
    group.finish();
}

/// 基准（需 `itoa`）：整数转拥有型字符串。
#[cfg(feature = "itoa")]
fn bench_convert_integer(c: &mut Criterion) {
    use axutils::utils::ConvertUtils;

    let mut group = c.benchmark_group("core/convert");
    group.bench_function("integer_to_string_i64", |b| {
        b.iter(|| black_box(ConvertUtils::integer_to_string(black_box(123_456_789_i64))));
    });
    group.finish();
}

/// 基准（需 `chrono`）：常用日期时间模板渲染。
#[cfg(feature = "chrono")]
fn bench_time_template(c: &mut Criterion) {
    use axutils::utils::TimeUtils;
    use chrono::NaiveDate;

    let dt = NaiveDate::from_ymd_opt(2026, 12, 24)
        .expect("valid date")
        .and_hms_milli_opt(9, 48, 41, 123)
        .expect("valid time");

    let mut group = c.benchmark_group("core/time");
    group.bench_function("format_datetime_chrono_default", |b| {
        b.iter(|| {
            let text = TimeUtils::format_datetime_chrono(black_box(dt), None).expect("format time");
            black_box(text)
        });
    });
    group.finish();
}

/// 基准（需 `config`）：`.env` 配置解析。
#[cfg(feature = "config")]
fn bench_config_env(c: &mut Criterion) {
    use axutils::config::{ConfigFormat, ConfigLoader};

    let loader = ConfigLoader::new();
    let sample = "\
APP_NAME=axutils\n\
APP_ENV=benchmark\n\
HOST=127.0.0.1\n\
PORT=8080\n\
LOG_LEVEL=info\n\
WORKERS=4\n\
TIMEOUT_MS=3000\n\
BASE_URL=http://${HOST}:${PORT}\n";

    let mut group = c.benchmark_group("core/config");
    group.bench_function("parse_env", |b| {
        b.iter(|| {
            let value = loader
                .parse_value(black_box(sample), ConfigFormat::Env)
                .expect("parse env");
            black_box(value)
        });
    });
    group.finish();
}

/// 聚合所有已启用 feature 对应的纯计算域基准分组。
fn bench_core_text(c: &mut Criterion) {
    bench_format_text(c);
    bench_core_structures(c);
    #[cfg(feature = "regex")]
    bench_regex_validation(c);
    #[cfg(feature = "itoa")]
    bench_convert_integer(c);
    #[cfg(feature = "chrono")]
    bench_time_template(c);
    #[cfg(feature = "config")]
    bench_config_env(c);
}

criterion_group!(benches, bench_core_text);
criterion_main!(benches);
