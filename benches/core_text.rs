//! 核心纯计算域热路径基准（覆盖 `axutils::codec`、`text`、`path`、`tree`、`concurrency` 及可选转换/模板/配置）。

use std::hint::black_box;

use axutils::{
    codec::hex,
    concurrency::KeyedAdmission,
    path,
    text::{format as text_format, mask, validate},
    tree,
};
use criterion::{Criterion, criterion_group, criterion_main};

/// 基准（默认可用）：HTML 转义字节快路径、占位符替换与脱敏热路径。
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
        b.iter(|| black_box(text_format::escape_html(black_box(html_sample))));
    });
    group.bench_function("replace_placeholders", |b| {
        b.iter(|| {
            black_box(text_format::replace_placeholders(
                black_box(template_sample),
                black_box(&replacements),
            ))
        });
    });
    group.bench_function("mask_ascii", |b| {
        b.iter(|| {
            black_box(mask::mask(
                black_box("13812345678"),
                black_box(&[(3, 7)]),
                None,
            ))
        });
    });
    group.bench_function("mask_unicode", |b| {
        b.iter(|| {
            black_box(mask::mask(
                black_box("甲乙丙丁戊己庚辛壬癸"),
                black_box(&[(1, 3), (5, 8)]),
                Some("***"),
            ))
        });
    });
    group.finish();
}

/// 基准（默认可用）：零依赖邮箱/大陆手机校验（彻底移除 `regex`）。
fn bench_zero_dep_validation(c: &mut Criterion) {
    let mut group = c.benchmark_group("core/validate");
    group.bench_function("is_phone_cn", |b| {
        b.iter(|| black_box(validate::is_phone_cn(black_box("13812345678"))));
    });
    group.bench_function("is_email", |b| {
        b.iter(|| {
            black_box(validate::is_email(black_box(
                "first.last+tag@example.co.uk",
            )))
        });
    });
    group.bench_function("is_email_strict", |b| {
        b.iter(|| {
            black_box(validate::is_email_strict(black_box(
                "first.last+tag@example.co.uk",
            )))
        });
    });
    group.finish();
}

/// 基准（默认可用）：静态查表 Hex 编码与单遍解码热路径。
fn bench_codec_hex(c: &mut Criterion) {
    let payload = vec![0xABu8; 1024];
    let encoded = hex::encode_lower(&payload).expect("hex encode");

    let mut group = c.benchmark_group("core/codec_hex");
    group.bench_function("encode_lower_1k", |b| {
        b.iter(|| black_box(hex::encode_lower(black_box(&payload)).expect("hex encode")));
    });
    group.bench_function("decode_1k", |b| {
        b.iter(|| black_box(hex::decode(black_box(&encoded)).expect("hex decode")));
    });
    group.finish();
}

/// 基准（默认可用）：路径拼接词法规范化、连续索引森林构建与 16 分片按键准入。
fn bench_core_structures(c: &mut Criterion) {
    let mut group = c.benchmark_group("core/structures");

    group.bench_function("path_join_normalize", |b| {
        b.iter(|| {
            black_box(path::join(black_box([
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

    // 构造 256 个节点的 4 层平铺记录，验证连续索引排序/二分构建森林开销。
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

    // 交替使用 16 个不同键压测 16 分片准入路径。
    let shard_keys: Vec<String> = (0..16).map(|i| format!("shard-key-{i:02}")).collect();
    let mut cursor = 0usize;
    group.bench_function("keyed_admission_16_keys", |b| {
        b.iter(|| {
            let key = &shard_keys[cursor & 15];
            cursor = cursor.wrapping_add(1);
            let permit = admission
                .try_enter(black_box(key.as_str()))
                .expect("permit");
            black_box(permit)
        });
    });

    group.finish();
}

/// 基准（需 `codec-int`）：整数转拥有型字符串（`itoa`）。
#[cfg(feature = "codec-int")]
fn bench_codec_integer(c: &mut Criterion) {
    use axutils::codec::int;

    let mut group = c.benchmark_group("core/codec_int");
    group.bench_function("integer_to_string_i64", |b| {
        b.iter(|| black_box(int::integer_to_string(black_box(123_456_789_i64))));
    });
    group.finish();
}

/// 基准（需 `codec-float`）：单引擎 `zmij` 浮点栈缓冲格式化。
#[cfg(feature = "codec-float")]
fn bench_codec_float_zmij(c: &mut Criterion) {
    use axutils::codec::float::{self, FloatBuffer};

    let mut buffer = FloatBuffer::default();
    let mut group = c.benchmark_group("core/codec_float");
    group.bench_function("zmij_f64_to_str", |b| {
        b.iter(|| {
            let text = float::float_to_str(black_box(123_456.789_012_3_f64), &mut buffer);
            black_box(text.len())
        });
    });
    group.bench_function("zmij_f64_to_string", |b| {
        b.iter(|| black_box(float::float_to_string(black_box(123_456.789_012_3_f64))));
    });
    group.finish();
}

/// 基准（需 `template-strfmt`）：`FlatMapSerializer` 混合快路径模板渲染。
#[cfg(feature = "template-strfmt")]
fn bench_strfmt_flat_map(c: &mut Criterion) {
    use axutils::text::template::{self, TemplateEngine};
    use serde::Serialize;

    #[derive(Serialize)]
    struct OrderContext<'a> {
        user: &'a str,
        order_id: u64,
        amount: f64,
        paid: bool,
    }

    let ctx = OrderContext {
        user: "alice",
        order_id: 20_260_001,
        amount: 199.95,
        paid: true,
    };
    let tpl = "user={user}, id={order_id}, amount={amount}, paid={paid}";

    let mut group = c.benchmark_group("core/template_strfmt");
    group.bench_function("flat_map_serializer", |b| {
        b.iter(|| {
            let rendered =
                template::render(black_box(tpl), black_box(&ctx), TemplateEngine::Strfmt)
                    .expect("render strfmt");
            black_box(rendered)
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
    bench_zero_dep_validation(c);
    bench_codec_hex(c);
    bench_core_structures(c);
    #[cfg(feature = "codec-int")]
    bench_codec_integer(c);
    #[cfg(feature = "codec-float")]
    bench_codec_float_zmij(c);
    #[cfg(feature = "template-strfmt")]
    bench_strfmt_flat_map(c);
    #[cfg(feature = "config")]
    bench_config_env(c);
}

criterion_group!(benches, bench_core_text);
criterion_main!(benches);
