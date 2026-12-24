//! Crypto 与 JWT 领域热路径基准骨架（覆盖 Hex、Base64、AES-GCM 与 JWT HS256 编解码）。

use std::hint::black_box;

use axutils::utils::CryptoUtils;
use criterion::{Criterion, criterion_group, criterion_main};

/// 基准（默认可用）：1 KiB 数据十六进制编码与解码。
fn bench_crypto_hex(c: &mut Criterion) {
    let payload = vec![0xABu8; 1024];
    let encoded = CryptoUtils::hex_encode(&payload).expect("hex encode");

    let mut group = c.benchmark_group("crypto/hex");
    group.bench_function("encode_lower_1k", |b| {
        b.iter(|| {
            let text = CryptoUtils::hex_encode(black_box(&payload)).expect("hex encode");
            black_box(text)
        });
    });
    group.bench_function("decode_1k", |b| {
        b.iter(|| {
            let bytes = CryptoUtils::hex_decode(black_box(&encoded)).expect("hex decode");
            black_box(bytes)
        });
    });
    group.finish();
}

/// 基准（需 `base64`）：1 KiB 数据标准 Base64 编解码。
#[cfg(feature = "base64")]
fn bench_crypto_base64(c: &mut Criterion) {
    use axutils::crypto::Base64Options;

    let payload = vec![0x5Au8; 1024];
    let encoded =
        CryptoUtils::base64_encode(&payload, Base64Options::STANDARD).expect("base64 encode");

    let mut group = c.benchmark_group("crypto/base64");
    group.bench_function("encode_standard_1k", |b| {
        b.iter(|| {
            let text = CryptoUtils::base64_encode(black_box(&payload), Base64Options::STANDARD)
                .expect("base64 encode");
            black_box(text)
        });
    });
    group.bench_function("decode_standard_1k", |b| {
        b.iter(|| {
            let bytes = CryptoUtils::base64_decode(black_box(&encoded), Base64Options::STANDARD)
                .expect("base64 decode");
            black_box(bytes)
        });
    });
    group.finish();
}

/// 基准（需 `aes`）：AES-256-GCM 显式 nonce 加密与解密（1 KiB）。
#[cfg(feature = "aes")]
fn bench_crypto_aes(c: &mut Criterion) {
    use axutils::crypto::{AesCipher, AesMode};

    let cipher = AesCipher::from_key_bytes([0x42u8; 32], AesMode::Gcm).expect("aes cipher");
    let nonce = [0x11u8; 12];
    let payload = vec![0xCDu8; 1024];
    let ciphertext = cipher
        .encrypt_with_iv(&payload, &nonce)
        .expect("aes encrypt");

    let mut group = c.benchmark_group("crypto/aes_gcm");
    group.bench_function("encrypt_1k", |b| {
        b.iter(|| {
            let out = cipher
                .encrypt_with_iv(black_box(&payload), black_box(&nonce))
                .expect("aes encrypt");
            black_box(out)
        });
    });
    group.bench_function("decrypt_1k", |b| {
        b.iter(|| {
            let out = cipher
                .decrypt_with_iv(black_box(&ciphertext), black_box(&nonce))
                .expect("aes decrypt");
            black_box(out)
        });
    });
    group.finish();
}

/// 基准（需 `jwt`）：HS256 签发与验签解码路径。
#[cfg(feature = "jwt")]
fn bench_jwt_hs256(c: &mut Criterion) {
    use std::collections::BTreeMap;

    use axutils::jwt::{
        JwtAlgorithm, JwtCodec, JwtConfig, JwtSigningKey, JwtValidation, JwtVerificationKey,
    };

    let secret = [0x33u8; 32];
    let config = JwtConfig::new(
        JwtAlgorithm::Hs256,
        Some(JwtSigningKey::from_hmac_secret(secret).expect("signing key")),
        Some(JwtVerificationKey::from_hmac_secret(secret).expect("verification key")),
        JwtValidation::new()
            .with_require_exp(false)
            .with_validate_exp(false),
    )
    .expect("jwt config");
    let codec = JwtCodec::new(config);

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
    group.bench_function("decode", |b| {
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
    bench_crypto_hex(c);
    #[cfg(feature = "base64")]
    bench_crypto_base64(c);
    #[cfg(feature = "aes")]
    bench_crypto_aes(c);
    #[cfg(feature = "jwt")]
    bench_jwt_hs256(c);
}

criterion_group!(benches, bench_crypto_jwt);
criterion_main!(benches);
