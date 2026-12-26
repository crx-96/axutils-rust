//! Codec、Crypto 与 JWT 领域热路径基准（覆盖 Hex、Base64、预展开 `AesCipher` GCM/CBC 与单遍 `JwtCodec`）。

use std::hint::black_box;

use axutils::codec::hex;
use criterion::{Criterion, criterion_group, criterion_main};

/// 基准（默认可用）：1 KiB 数据静态查表十六进制编码与解码。
fn bench_codec_hex(c: &mut Criterion) {
    let payload = vec![0xABu8; 1024];
    let encoded = hex::encode_lower(&payload).expect("hex encode");

    let mut group = c.benchmark_group("crypto/hex");
    group.bench_function("encode_lower_1k", |b| {
        b.iter(|| {
            let text = hex::encode_lower(black_box(&payload)).expect("hex encode");
            black_box(text)
        });
    });
    group.bench_function("decode_1k", |b| {
        b.iter(|| {
            let bytes = hex::decode(black_box(&encoded)).expect("hex decode");
            black_box(bytes)
        });
    });
    group.finish();
}

/// 基准（需 `base64`）：1 KiB 数据标准 Base64 编解码。
#[cfg(feature = "base64")]
fn bench_codec_base64(c: &mut Criterion) {
    use axutils::codec::base64::{self, Base64Options};

    let payload = vec![0x5Au8; 1024];
    let encoded = base64::encode(&payload, Base64Options::STANDARD).expect("base64 encode");

    let mut group = c.benchmark_group("crypto/base64");
    group.bench_function("encode_standard_1k", |b| {
        b.iter(|| {
            let text = base64::encode(black_box(&payload), Base64Options::STANDARD)
                .expect("base64 encode");
            black_box(text)
        });
    });
    group.bench_function("decode_standard_1k", |b| {
        b.iter(|| {
            let bytes = base64::decode(black_box(&encoded), Base64Options::STANDARD)
                .expect("base64 decode");
            black_box(bytes)
        });
    });
    group.finish();
}

/// 基准（需 `aes`）：构造期预展开轮密钥的 AES-256-GCM 与 AES-256-CBC-PKCS7 加解密（1 KiB）。
#[cfg(feature = "aes")]
fn bench_crypto_aes(c: &mut Criterion) {
    use axutils::crypto::{AesCipher, AesMode};

    let gcm_cipher = AesCipher::from_key_bytes([0x42u8; 32], AesMode::Gcm).expect("gcm cipher");
    let nonce = [0x11u8; 12];
    let payload = vec![0xCDu8; 1024];
    let gcm_ciphertext = gcm_cipher
        .encrypt_with_iv(&payload, &nonce)
        .expect("gcm encrypt");

    let mut group = c.benchmark_group("crypto/aes_gcm");
    group.bench_function("encrypt_1k", |b| {
        b.iter(|| {
            let out = gcm_cipher
                .encrypt_with_iv(black_box(&payload), black_box(&nonce))
                .expect("gcm encrypt");
            black_box(out)
        });
    });
    group.bench_function("decrypt_1k", |b| {
        b.iter(|| {
            let out = gcm_cipher
                .decrypt_with_iv(black_box(&gcm_ciphertext), black_box(&nonce))
                .expect("gcm decrypt");
            black_box(out)
        });
    });
    group.finish();

    let cbc_cipher =
        AesCipher::from_key_bytes([0x42u8; 32], AesMode::CbcPkcs7).expect("cbc cipher");
    let iv = [0x22u8; 16];
    let cbc_ciphertext = cbc_cipher
        .encrypt_with_iv(&payload, &iv)
        .expect("cbc encrypt");

    let mut cbc_group = c.benchmark_group("crypto/aes_cbc");
    cbc_group.bench_function("encrypt_1k", |b| {
        b.iter(|| {
            let out = cbc_cipher
                .encrypt_with_iv(black_box(&payload), black_box(&iv))
                .expect("cbc encrypt");
            black_box(out)
        });
    });
    cbc_group.bench_function("decrypt_1k", |b| {
        b.iter(|| {
            let out = cbc_cipher
                .decrypt_with_iv(black_box(&cbc_ciphertext), black_box(&iv))
                .expect("cbc decrypt");
            black_box(out)
        });
    });
    cbc_group.finish();
}

/// 基准（需 `jwt`）：HS256 签发与先验签单遍有界解码路径。
#[cfg(feature = "jwt")]
fn bench_jwt_hs256(c: &mut Criterion) {
    use std::collections::BTreeMap;

    use axutils::jwt::{JwtAlgorithm, JwtCodec, JwtSigningKey, JwtValidation, JwtVerificationKey};

    let secret = [0x33u8; 32];
    let codec = JwtCodec::duplex(
        JwtAlgorithm::Hs256,
        JwtSigningKey::from_hmac_secret(secret).expect("signing key"),
        JwtVerificationKey::from_hmac_secret(secret).expect("verification key"),
        JwtValidation::new()
            .with_require_exp(false)
            .with_validate_exp(false),
    )
    .expect("jwt duplex codec");

    let mut claims = BTreeMap::new();
    claims.insert("sub", "user-42");
    claims.insert("iss", "axutils-bench");
    claims.insert("role", "reader");
    let token = codec.encode(&claims).expect("jwt encode");

    let mut group = c.benchmark_group("jwt/hs256");
    group.bench_function("encode", |b| {
        b.iter(|| {
            let signed = codec.encode(black_box(&claims)).expect("jwt encode");
            black_box(signed)
        });
    });
    group.bench_function("decode_single_pass", |b| {
        b.iter(|| {
            let decoded: BTreeMap<String, String> =
                codec.decode(black_box(&token)).expect("jwt decode");
            black_box(decoded)
        });
    });
    group.finish();
}

/// 聚合所有已启用 feature 对应的基准分组。
fn bench_crypto_jwt(c: &mut Criterion) {
    bench_codec_hex(c);
    #[cfg(feature = "base64")]
    bench_codec_base64(c);
    #[cfg(feature = "aes")]
    bench_crypto_aes(c);
    #[cfg(feature = "jwt")]
    bench_jwt_hs256(c);
}

criterion_group!(benches, bench_crypto_jwt);
criterion_main!(benches);
