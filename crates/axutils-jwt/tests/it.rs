//! `axutils-jwt` 单集成测试套件：覆盖 12 种算法、先验签安全契约、单遍有界解码、时钟注入、全局槽隔离与脱敏观测。

use std::{
    collections::HashMap,
    error::Error as _,
    fs,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

#[cfg(any(feature = "global", feature = "tracing"))]
use std::sync::Arc;

use axutils_codec::base64::{self, Base64Options};
use axutils_core::error::{ErrorCategory, ErrorMeta};
use axutils_jwt::{
    Clock, JwtAlgorithm, JwtCodec, JwtConfig, JwtError, JwtSigningKey, JwtValidation,
    JwtVerificationKey, SystemClock,
};
use jsonwebtoken::{
    Algorithm as BackendAlgorithm, DecodingKey as BackendDecodingKey,
    EncodingKey as BackendEncodingKey, Header as BackendHeader, crypto as jwt_crypto,
};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, MapAccess, Visitor},
    ser::SerializeMap,
};
use serde_json::{Map as JsonMap, Value as JsonValue};

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct BasicClaims {
    exp: u64,
    sub: String,
}

#[derive(Debug)]
struct FixedClock {
    now: u64,
    calls: AtomicUsize,
}

impl FixedClock {
    fn new(now: u64) -> Self {
        Self {
            now,
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

impl Clock for FixedClock {
    fn now_seconds(&self) -> Result<u64, JwtError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(self.now)
    }
}

struct FailingClock;

impl Clock for FailingClock {
    fn now_seconds(&self) -> Result<u64, JwtError> {
        Err(JwtError::InvalidClaim { claim: "clock" })
    }
}

fn fixture(name: &str) -> String {
    fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name),
    )
    .unwrap_or_else(|_| panic!("missing or unreadable JWT test fixture `{name}`"))
}

fn hmac_codec(validation: JwtValidation) -> JwtCodec {
    JwtCodec::duplex(
        JwtAlgorithm::Hs256,
        JwtSigningKey::from_hmac_secret([0x11; 32]).unwrap(),
        JwtVerificationKey::from_hmac_secret([0x11; 32]).unwrap(),
        validation,
    )
    .unwrap()
}

fn algorithm_codec(algorithm: JwtAlgorithm) -> JwtCodec {
    if matches!(
        algorithm,
        JwtAlgorithm::Hs256 | JwtAlgorithm::Hs384 | JwtAlgorithm::Hs512
    ) {
        return JwtCodec::duplex(
            algorithm,
            JwtSigningKey::from_hmac_secret([0x11; 64]).unwrap(),
            JwtVerificationKey::from_hmac_secret([0x11; 64]).unwrap(),
            JwtValidation::new(),
        )
        .unwrap();
    }
    let (signing, verification) = match algorithm {
        JwtAlgorithm::Rs256
        | JwtAlgorithm::Rs384
        | JwtAlgorithm::Rs512
        | JwtAlgorithm::Ps256
        | JwtAlgorithm::Ps384
        | JwtAlgorithm::Ps512 => (
            JwtSigningKey::from_rsa_pem(fixture("rsa_private.pem").as_bytes()).unwrap(),
            JwtVerificationKey::from_rsa_pem(fixture("rsa_public.pem").as_bytes()).unwrap(),
        ),
        JwtAlgorithm::Es256 => (
            JwtSigningKey::from_ec_pem(fixture("ec256_private.pem").as_bytes()).unwrap(),
            JwtVerificationKey::from_ec_pem(fixture("ec256_public.pem").as_bytes()).unwrap(),
        ),
        JwtAlgorithm::Es384 => (
            JwtSigningKey::from_ec_pem(fixture("ec384_private.pem").as_bytes()).unwrap(),
            JwtVerificationKey::from_ec_pem(fixture("ec384_public.pem").as_bytes()).unwrap(),
        ),
        JwtAlgorithm::Ed25519 => (
            JwtSigningKey::from_ed_pem(fixture("ed25519_private.pem").as_bytes()).unwrap(),
            JwtVerificationKey::from_ed_pem(fixture("ed25519_public.pem").as_bytes()).unwrap(),
        ),
        _ => unreachable!(),
    };
    JwtCodec::duplex(algorithm, signing, verification, JwtValidation::new()).unwrap()
}

fn b64url(input: &[u8]) -> String {
    base64::encode(input, Base64Options::URL_SAFE_NO_PAD).unwrap()
}

fn replace_header(token: &str, header_json: &str) -> String {
    let mut parts = token.split('.');
    let _old_header = parts.next().unwrap();
    let payload = parts.next().unwrap();
    let signature = parts.next().unwrap();
    format!(
        "{}.{}.{}",
        b64url(header_json.as_bytes()),
        payload,
        signature
    )
}

fn sign_raw_hs256(secret: &[u8], payload_segment: &str) -> String {
    let header_segment = b64url(br#"{"typ":"JWT","alg":"HS256"}"#);
    let signing_input = format!("{header_segment}.{payload_segment}");
    let key = BackendEncodingKey::from_secret(secret).unwrap();
    let signature = jwt_crypto::sign(signing_input.as_bytes(), &key, BackendAlgorithm::HS256)
        .expect("backend HS256 sign");
    format!("{signing_input}.{signature}")
}

#[test]
fn all_twelve_algorithms_round_trip_and_reject_header_alg_tampering() {
    let algorithms = [
        (JwtAlgorithm::Hs256, "HS256"),
        (JwtAlgorithm::Hs384, "HS384"),
        (JwtAlgorithm::Hs512, "HS512"),
        (JwtAlgorithm::Rs256, "RS256"),
        (JwtAlgorithm::Rs384, "RS384"),
        (JwtAlgorithm::Rs512, "RS512"),
        (JwtAlgorithm::Ps256, "PS256"),
        (JwtAlgorithm::Ps384, "PS384"),
        (JwtAlgorithm::Ps512, "PS512"),
        (JwtAlgorithm::Es256, "ES256"),
        (JwtAlgorithm::Es384, "ES384"),
        (JwtAlgorithm::Ed25519, "EdDSA"),
    ];
    assert_eq!(algorithms.len(), 12);

    for (algorithm, expected_name) in algorithms {
        assert_eq!(algorithm.as_str(), expected_name);
        let codec = algorithm_codec(algorithm);
        assert_eq!(codec.algorithm(), algorithm);

        let claims = BasicClaims {
            exp: 2_000_000_000,
            sub: format!("alg-{expected_name}"),
        };
        let token = codec.encode(&claims).unwrap();
        let expected_header = b64url(
            serde_json::to_vec(&BackendHeader::new(match algorithm {
                JwtAlgorithm::Hs256 => BackendAlgorithm::HS256,
                JwtAlgorithm::Hs384 => BackendAlgorithm::HS384,
                JwtAlgorithm::Hs512 => BackendAlgorithm::HS512,
                JwtAlgorithm::Rs256 => BackendAlgorithm::RS256,
                JwtAlgorithm::Rs384 => BackendAlgorithm::RS384,
                JwtAlgorithm::Rs512 => BackendAlgorithm::RS512,
                JwtAlgorithm::Ps256 => BackendAlgorithm::PS256,
                JwtAlgorithm::Ps384 => BackendAlgorithm::PS384,
                JwtAlgorithm::Ps512 => BackendAlgorithm::PS512,
                JwtAlgorithm::Es256 => BackendAlgorithm::ES256,
                JwtAlgorithm::Es384 => BackendAlgorithm::ES384,
                JwtAlgorithm::Ed25519 => BackendAlgorithm::EdDSA,
                _ => unreachable!(),
            }))
            .unwrap()
            .as_slice(),
        );
        assert!(token.starts_with(&format!("{expected_header}.")));

        let decoded: BasicClaims = codec.decode_at(&token, 1_900_000_000).unwrap();
        assert_eq!(decoded, claims);

        let tampered_alg = if algorithm == JwtAlgorithm::Hs256 {
            "HS512"
        } else {
            "HS256"
        };
        let tampered_header = replace_header(
            &token,
            &format!(r#"{{"typ":"JWT","alg":"{tampered_alg}"}}"#),
        );
        assert!(matches!(
            codec.decode_at::<BasicClaims>(&tampered_header, 1_900_000_000),
            Err(JwtError::InvalidHeader { field: "alg" })
        ));
    }
}

#[test]
fn der_key_constructors_round_trip_each_asymmetric_family() {
    let rsa_private = BackendEncodingKey::from_rsa_pem(fixture("rsa_private.pem").as_bytes())
        .unwrap()
        .as_bytes()
        .to_vec();
    let rsa_public = BackendDecodingKey::from_rsa_pem(fixture("rsa_public.pem").as_bytes())
        .unwrap()
        .try_get_as_bytes()
        .unwrap()
        .to_vec();
    for algorithm in [
        JwtAlgorithm::Rs256,
        JwtAlgorithm::Rs384,
        JwtAlgorithm::Rs512,
        JwtAlgorithm::Ps256,
        JwtAlgorithm::Ps384,
        JwtAlgorithm::Ps512,
    ] {
        let codec = JwtCodec::duplex(
            algorithm,
            JwtSigningKey::from_rsa_der(&rsa_private).unwrap(),
            JwtVerificationKey::from_rsa_der(&rsa_public).unwrap(),
            JwtValidation::new(),
        )
        .unwrap();
        let claims = BasicClaims {
            exp: 2_000_000_000,
            sub: "rsa-der".to_owned(),
        };
        let token = codec.encode(&claims).unwrap();
        assert_eq!(
            codec
                .decode_at::<BasicClaims>(&token, 1_900_000_000)
                .unwrap(),
            claims
        );
    }

    for (algorithm, priv_name, pub_name) in [
        (JwtAlgorithm::Es256, "ec256_private.pem", "ec256_public.pem"),
        (JwtAlgorithm::Es384, "ec384_private.pem", "ec384_public.pem"),
    ] {
        let private = BackendEncodingKey::from_ec_pem(fixture(priv_name).as_bytes())
            .unwrap()
            .as_bytes()
            .to_vec();
        let public = BackendDecodingKey::from_ec_pem(fixture(pub_name).as_bytes())
            .unwrap()
            .try_get_as_bytes()
            .unwrap()
            .to_vec();
        let codec = JwtCodec::duplex(
            algorithm,
            JwtSigningKey::from_ec_der(&private).unwrap(),
            JwtVerificationKey::from_ec_der(&public).unwrap(),
            JwtValidation::new(),
        )
        .unwrap();
        let claims = BasicClaims {
            exp: 2_000_000_000,
            sub: "ec-der".to_owned(),
        };
        let token = codec.encode(&claims).unwrap();
        assert_eq!(
            codec
                .decode_at::<BasicClaims>(&token, 1_900_000_000)
                .unwrap(),
            claims
        );
    }

    let ed_private = BackendEncodingKey::from_ed_pem(fixture("ed25519_private.pem").as_bytes())
        .unwrap()
        .as_bytes()
        .to_vec();
    let ed_public = BackendDecodingKey::from_ed_pem(fixture("ed25519_public.pem").as_bytes())
        .unwrap()
        .try_get_as_bytes()
        .unwrap()
        .to_vec();
    let codec = JwtCodec::duplex(
        JwtAlgorithm::Ed25519,
        JwtSigningKey::from_ed_der(&ed_private).unwrap(),
        JwtVerificationKey::from_ed_der(&ed_public).unwrap(),
        JwtValidation::new(),
    )
    .unwrap();
    let claims = BasicClaims {
        exp: 2_000_000_000,
        sub: "ed-der".to_owned(),
    };
    let token = codec.encode(&claims).unwrap();
    assert_eq!(
        codec
            .decode_at::<BasicClaims>(&token, 1_900_000_000)
            .unwrap(),
        claims
    );
}

#[test]
fn signer_verifier_duplex_and_clone_share_keys_cleanly() {
    let signer = JwtCodec::signer(
        JwtAlgorithm::Hs256,
        JwtSigningKey::from_hmac_secret([0x44; 32]).unwrap(),
    )
    .unwrap();
    let verifier = JwtCodec::verifier(
        JwtAlgorithm::Hs256,
        JwtVerificationKey::from_hmac_secret([0x44; 32]).unwrap(),
        JwtValidation::new(),
    )
    .unwrap();

    // 仅签发编解码器先检 Header 结构，再报缺失验证密钥。
    assert!(matches!(
        signer.decode::<JsonValue>("not-a-token"),
        Err(JwtError::InvalidHeader { field: "segments" })
    ));
    let claims = BasicClaims {
        exp: 2_000_000_000,
        sub: "split-role".to_owned(),
    };
    let token = signer.encode(&claims).unwrap();
    assert!(matches!(
        signer.decode_at::<BasicClaims>(&token, 1_900_000_000),
        Err(JwtError::MissingVerificationKey)
    ));
    assert!(matches!(
        verifier.encode(&claims),
        Err(JwtError::MissingSigningKey)
    ));
    assert_eq!(
        verifier
            .decode_at::<BasicClaims>(&token, 1_900_000_000)
            .unwrap(),
        claims
    );

    // Clone 跨线程并发共享，且 with_clock 独立互不干扰。
    let shared_verifier = verifier.clone().with_clock(FixedClock::new(1_900_000_000));
    let expired_verifier = verifier.with_clock(FixedClock::new(2_000_000_061));
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let v = shared_verifier.clone();
            let t = token.clone();
            thread::spawn(move || v.decode::<BasicClaims>(&t).unwrap())
        })
        .collect();
    for handle in handles {
        assert_eq!(handle.join().unwrap(), claims);
    }
    assert!(matches!(
        expired_verifier.decode::<BasicClaims>(&token),
        Err(JwtError::InvalidClaim { claim: "exp" })
    ));
}

#[test]
fn unverified_malformed_and_deeply_nested_payloads_are_rejected_at_signature_before_parsing() {
    let codec = hmac_codec(JwtValidation::new().with_require_exp(false));
    let valid_header = b64url(br#"{"typ":"JWT","alg":"HS256"}"#);

    // 1. 20,000 层恶意超深嵌套 JSON + 伪造签名（总长度在 64 KiB 内）：
    //    必须在密码学验签阶段零 Base64 解码、零 JSON 解析直接拦截并返回 InvalidToken { segment: "token" }。
    let depth = 10_000;
    let mut deep_json = String::with_capacity(depth * 2);
    for _ in 0..depth {
        deep_json.push('[');
    }
    for _ in 0..depth {
        deep_json.push(']');
    }
    let deep_payload_b64 = b64url(deep_json.as_bytes());
    let forged_deep_token =
        format!("{valid_header}.{deep_payload_b64}.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
    assert!(forged_deep_token.len() < 64 * 1024);
    assert!(matches!(
        codec.decode::<JsonValue>(&forged_deep_token),
        Err(JwtError::InvalidToken { segment: "token" })
    ));

    // 2. 非法 Base64 payload + 伪造签名：先验签失败，不再提前暴露 payload_base64。
    let forged_bad_b64 =
        format!("{valid_header}.!!!not-base64!!!.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
    assert!(matches!(
        codec.decode::<JsonValue>(&forged_bad_b64),
        Err(JwtError::InvalidToken { segment: "token" })
    ));

    // 3. 超过 32 KiB 的未认证 payload + 伪造签名（总 token <= 64 KiB）：先验签失败。
    let oversized_raw = vec![b'a'; 36 * 1024];
    let oversized_b64 = b64url(&oversized_raw);
    let forged_oversized =
        format!("{valid_header}.{oversized_b64}.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
    assert!(forged_oversized.len() <= 64 * 1024);
    assert!(matches!(
        codec.decode::<JsonValue>(&forged_oversized),
        Err(JwtError::InvalidToken { segment: "token" })
    ));

    // 4. 篡改 payload 内容但保留旧签名：验签先于标准声明与 JSON 解析失败。
    let signed_token = codec.encode(&serde_json::json!({"sub": "alice"})).unwrap();
    let parts: Vec<&str> = signed_token.split('.').collect();
    let tampered_payload = b64url(br#"{"sub":"mallory","exp":"not-a-number"}"#);
    let tampered_token = format!("{}.{}.{}", parts[0], tampered_payload, parts[2]);
    assert!(matches!(
        codec.decode::<JsonValue>(&tampered_token),
        Err(JwtError::InvalidToken { segment: "token" })
    ));
}

#[test]
fn verified_deeply_nested_and_malformed_payloads_trigger_post_verify_budget_rejection() {
    let secret = [0x11; 32];
    let codec = hmac_codec(JwtValidation::new().with_require_exp(false));

    // 1. 合法签名的 32 层嵌套 JSON 允许通过；33 层与 500 层（超 serde_json 递归上限）均安全拒绝且不栈溢出。
    let make_nested = |depth: usize| {
        let mut value = JsonValue::Null;
        for _ in 0..depth {
            let mut obj = JsonMap::new();
            obj.insert("n".to_owned(), value);
            value = JsonValue::Object(obj);
        }
        value
    };
    let ok_32 = codec.encode(&make_nested(32)).unwrap();
    assert!(codec.decode::<JsonValue>(&ok_32).is_ok());
    assert!(matches!(
        codec.encode(&make_nested(33)),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));

    let signed_33 = sign_raw_hs256(
        &secret,
        &b64url(&serde_json::to_vec(&make_nested(33)).unwrap()),
    );
    assert!(matches!(
        codec.decode::<JsonValue>(&signed_33),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));

    // 构造 500 层嵌套 JSON 对象并由正确密钥签名，验证常数空间深度预算拦截而不发生栈溢出。
    let mut deep_500 = String::new();
    for _ in 0..500 {
        deep_500.push_str(r#"{"a":"#);
    }
    deep_500.push('0');
    for _ in 0..500 {
        deep_500.push('}');
    }
    let signed_500 = sign_raw_hs256(&secret, &b64url(deep_500.as_bytes()));
    assert!(matches!(
        codec.decode::<JsonValue>(&signed_500),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));

    // 2. 合法签名的非法 Base64 payload -> 验签后准确报告 payload_base64。
    let signed_bad_b64 = sign_raw_hs256(&secret, "!!!not_base64!!!");
    assert!(matches!(
        codec.decode::<JsonValue>(&signed_bad_b64),
        Err(JwtError::InvalidToken {
            segment: "payload_base64"
        })
    ));

    // 3. 合法签名的 >32 KiB payload -> 验签后准确报告 claims_size。
    let oversized_json = format!(r#"{{"d":"{}"}}"#, "x".repeat(32 * 1024));
    let signed_oversized = sign_raw_hs256(&secret, &b64url(oversized_json.as_bytes()));
    assert!(matches!(
        codec.decode::<JsonValue>(&signed_oversized),
        Err(JwtError::InvalidToken {
            segment: "claims_size"
        })
    ));

    // 4. 合法签名的非对象根（JSON 数组）与重复键（含 Unicode 转义等价重复键）。
    let signed_array_root = sign_raw_hs256(&secret, &b64url(br#"[1, 2, 3]"#));
    assert!(matches!(
        codec.decode::<JsonValue>(&signed_array_root),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));
    let signed_dup_top = sign_raw_hs256(&secret, &b64url(br#"{"sub":"a","\u0073ub":"b"}"#));
    assert!(matches!(
        codec.decode::<JsonValue>(&signed_dup_top),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));

    // 5. 被目标结构体忽略的未知字段内暗藏重复键、超限数组或超限对象，单遍解码器必须拦截。
    #[derive(Debug, Deserialize)]
    struct OnlySub {
        #[allow(dead_code)]
        sub: String,
    }
    let signed_hidden_dup = sign_raw_hs256(
        &secret,
        &b64url(br#"{"sub":"alice","ignored":{"k":1,"k":2}}"#),
    );
    assert!(matches!(
        codec.decode::<OnlySub>(&signed_hidden_dup),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));

    let hidden_big_array = serde_json::json!({
        "sub": "alice",
        "ignored": (0..257).collect::<Vec<u32>>()
    });
    let signed_hidden_array = sign_raw_hs256(
        &secret,
        &b64url(&serde_json::to_vec(&hidden_big_array).unwrap()),
    );
    assert!(matches!(
        codec.decode::<OnlySub>(&signed_hidden_array),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));

    // 6. 标准声明值为含重复键的对象 -> 结构预算优先于 InvalidClaim。
    let signed_dup_in_exp = sign_raw_hs256(&secret, &b64url(br#"{"exp":{"x":1,"x":2}}"#));
    assert!(matches!(
        codec.decode::<JsonValue>(&signed_dup_in_exp),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));

    // 7. 顶层 257 成员、嵌套对象 257 成员、嵌套数组 257 元素与强类型 `IgnoredAny` 根解码均正确拦截或校验。
    let mut top_257 = JsonMap::new();
    for i in 0..257 {
        top_257.insert(format!("f{i}"), JsonValue::Null);
    }
    let signed_top_257 = sign_raw_hs256(&secret, &b64url(&serde_json::to_vec(&top_257).unwrap()));
    assert!(matches!(
        codec.decode::<JsonValue>(&signed_top_257),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));

    let nested_257_obj = serde_json::json!({ "nested": top_257 });
    let signed_nested_obj = sign_raw_hs256(
        &secret,
        &b64url(&serde_json::to_vec(&nested_257_obj).unwrap()),
    );
    assert!(matches!(
        codec.decode::<JsonValue>(&signed_nested_obj),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));

    let nested_257_arr = serde_json::json!({ "arr": (0..257).collect::<Vec<u32>>() });
    let signed_nested_arr = sign_raw_hs256(
        &secret,
        &b64url(&serde_json::to_vec(&nested_257_arr).unwrap()),
    );
    assert!(matches!(
        codec.decode::<JsonValue>(&signed_nested_arr),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));

    // 目标类型为 IgnoredAny 时仍须校验结构预算与标准声明。
    let valid_min = codec
        .encode(&serde_json::json!({ "sub": "ignored-root", "opt": null, "flt": 1.5, "neg": -42 }))
        .unwrap();
    assert!(codec.decode::<de::IgnoredAny>(&valid_min).is_ok());
    assert!(matches!(
        codec.decode::<de::IgnoredAny>(&signed_dup_top),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));
}

#[test]
fn header_size_limit_and_structural_boundaries_are_enforced() {
    let codec = hmac_codec(JwtValidation::new());
    let token = codec
        .encode(&BasicClaims {
            exp: 2_000_000_000,
            sub: "header-checks".to_owned(),
        })
        .unwrap();
    let parts: Vec<&str> = token.split('.').collect();
    let (valid_header, valid_payload, valid_sig) = (parts[0], parts[1], parts[2]);

    // Header 编码段超过 1 KiB -> 直接返回 InvalidHeader { field: "size" }。
    let oversized_header = "A".repeat(1025);
    let oversized_header_token = format!("{oversized_header}.{valid_payload}.{valid_sig}");
    assert!(matches!(
        codec.decode_at::<BasicClaims>(&oversized_header_token, 1_900_000_000),
        Err(JwtError::InvalidHeader { field: "size" })
    ));

    // 未知 Header 字段、重复 Header 字段、错误 typ、非法 Base64、尾随数据。
    let unknown_field = replace_header(&token, r#"{"typ":"JWT","alg":"HS256","kid":"key-1"}"#);
    assert!(matches!(
        codec.decode_at::<BasicClaims>(&unknown_field, 1_900_000_000),
        Err(JwtError::InvalidHeader { field: "json" })
    ));
    let duplicate_field = replace_header(&token, r#"{"typ":"JWT","alg":"HS256","alg":"HS256"}"#);
    assert!(matches!(
        codec.decode_at::<BasicClaims>(&duplicate_field, 1_900_000_000),
        Err(JwtError::InvalidHeader { field: "json" })
    ));
    let wrong_typ = replace_header(&token, r#"{"typ":"JOSE","alg":"HS256"}"#);
    assert!(matches!(
        codec.decode_at::<BasicClaims>(&wrong_typ, 1_900_000_000),
        Err(JwtError::InvalidHeader { field: "typ" })
    ));
    let trailing_header = replace_header(&token, r#"{"typ":"JWT","alg":"HS256"} trailing"#);
    assert!(matches!(
        codec.decode_at::<BasicClaims>(&trailing_header, 1_900_000_000),
        Err(JwtError::InvalidHeader { field: "trailing" })
    ));
    let invalid_header_b64 = format!("!.{valid_payload}.{valid_sig}");
    assert!(matches!(
        codec.decode_at::<BasicClaims>(&invalid_header_b64, 1_900_000_000),
        Err(JwtError::InvalidHeader { field: "base64" })
    ));

    // 分段错误：缺段、多段、空 header、空 payload、空 signature。
    assert!(matches!(
        codec.decode_at::<BasicClaims>(&format!("{valid_header}.{valid_payload}"), 1),
        Err(JwtError::InvalidHeader { field: "segments" })
    ));
    assert!(matches!(
        codec.decode_at::<BasicClaims>(&format!("{token}.extra"), 1),
        Err(JwtError::InvalidHeader { field: "segments" })
    ));
    assert!(matches!(
        codec.decode_at::<BasicClaims>(&format!(".{valid_payload}.{valid_sig}"), 1),
        Err(JwtError::InvalidHeader { field: "missing" })
    ));
    assert!(matches!(
        codec.decode_at::<BasicClaims>(&format!("{valid_header}..{valid_sig}"), 1),
        Err(JwtError::InvalidHeader { field: "segments" })
    ));
    assert!(matches!(
        codec.decode_at::<BasicClaims>(&format!("{valid_header}.{valid_payload}."), 1),
        Err(JwtError::InvalidHeader { field: "segments" })
    ));

    // 恰好 64 KiB 通过长度门控并在验签阶段失败；64 KiB + 1 返回 TokenTooLarge。
    let exact_sig_len = 64 * 1024 - valid_header.len() - valid_payload.len() - 2;
    let exact_64k = format!(
        "{valid_header}.{valid_payload}.{}",
        "A".repeat(exact_sig_len)
    );
    assert_eq!(exact_64k.len(), 64 * 1024);
    assert!(matches!(
        codec.decode_at::<BasicClaims>(&exact_64k, 1_900_000_000),
        Err(JwtError::InvalidToken { segment: "token" })
    ));
    let over_64k = "x".repeat(64 * 1024 + 1);
    assert!(matches!(
        codec.decode_at::<BasicClaims>(&over_64k, 1_900_000_000),
        Err(JwtError::TokenTooLarge {
            length: 65537,
            limit: 65536
        })
    ));
}

#[test]
fn standard_claims_clock_injection_and_iat_nbf_exp_boundaries() {
    // 1. exp 与 leeway 边界 + 注入 Clock。
    let exp_codec = hmac_codec(JwtValidation::new());
    let at_boundary = exp_codec
        .encode(&serde_json::json!({ "exp": 1_900_000_000u64 - 60 }))
        .unwrap();
    let clock = FixedClock::new(1_900_000_000);
    assert!(
        exp_codec
            .decode_with_clock::<JsonValue, _>(&at_boundary, &clock)
            .is_ok()
    );
    assert_eq!(clock.calls(), 1);

    let past_boundary = exp_codec
        .encode(&serde_json::json!({ "exp": 1_900_000_000u64 - 61 }))
        .unwrap();
    assert!(matches!(
        exp_codec.decode_with_clock::<JsonValue, _>(&past_boundary, &clock),
        Err(JwtError::InvalidClaim { claim: "exp" })
    ));

    // 失败时钟应传播 clock 声明错误；关闭时间比较时不应调用时钟。
    assert!(matches!(
        exp_codec.decode_with_clock::<JsonValue, _>(&at_boundary, &FailingClock),
        Err(JwtError::InvalidClaim { claim: "clock" })
    ));
    let no_time_codec = hmac_codec(
        JwtValidation::new()
            .with_require_exp(false)
            .with_validate_exp(false),
    );
    let no_time_token = no_time_codec
        .encode(&serde_json::json!({"sub": "ok"}))
        .unwrap();
    let unused_clock = FixedClock::new(1);
    assert!(
        no_time_codec
            .decode_with_clock::<JsonValue, _>(&no_time_token, &unused_clock)
            .is_ok()
    );
    assert_eq!(unused_clock.calls(), 0);
    assert!(SystemClock.now_seconds().unwrap() > 0);

    // 关闭 exp 时间比较时仍须检查类型合法性（拒绝浮点数）。
    let malformed_exp_codec = hmac_codec(JwtValidation::new().with_validate_exp(false));
    let malformed_exp = malformed_exp_codec
        .encode(&serde_json::json!({ "exp": 1.0 }))
        .unwrap();
    assert!(matches!(
        malformed_exp_codec.decode_at::<JsonValue>(&malformed_exp, 1),
        Err(JwtError::InvalidClaim { claim: "exp" })
    ));

    // 2. nbf 边界与溢出。
    let nbf_codec = hmac_codec(
        JwtValidation::new()
            .with_require_exp(false)
            .with_require_nbf(true)
            .with_validate_nbf(true),
    );
    let missing_nbf = nbf_codec.encode(&serde_json::json!({})).unwrap();
    assert!(matches!(
        nbf_codec.decode_at::<JsonValue>(&missing_nbf, 1_900_000_000),
        Err(JwtError::MissingRequiredClaim { claim: "nbf" })
    ));
    let nbf_ok = nbf_codec
        .encode(&serde_json::json!({ "nbf": 1_900_000_000u64 + 60 }))
        .unwrap();
    assert!(
        nbf_codec
            .decode_at::<JsonValue>(&nbf_ok, 1_900_000_000)
            .is_ok()
    );
    let nbf_future = nbf_codec
        .encode(&serde_json::json!({ "nbf": 1_900_000_000u64 + 61 }))
        .unwrap();
    assert!(matches!(
        nbf_codec.decode_at::<JsonValue>(&nbf_future, 1_900_000_000),
        Err(JwtError::InvalidClaim { claim: "nbf" })
    ));
    let nbf_zero = nbf_codec.encode(&serde_json::json!({ "nbf": 0 })).unwrap();
    assert!(matches!(
        nbf_codec.decode_at::<JsonValue>(&nbf_zero, u64::MAX),
        Err(JwtError::InvalidClaim { claim: "nbf" })
    ));

    // 3. iat 存在性、边界与溢出。
    let iat_codec = hmac_codec(
        JwtValidation::new()
            .with_require_exp(false)
            .with_require_iat(true)
            .with_validate_iat(true),
    );
    let missing_iat = iat_codec.encode(&serde_json::json!({})).unwrap();
    assert!(matches!(
        iat_codec.decode_at::<JsonValue>(&missing_iat, 1_900_000_000),
        Err(JwtError::MissingRequiredClaim { claim: "iat" })
    ));
    let iat_ok = iat_codec
        .encode(&serde_json::json!({ "iat": 1_900_000_000u64 + 60 }))
        .unwrap();
    assert!(
        iat_codec
            .decode_at::<JsonValue>(&iat_ok, 1_900_000_000)
            .is_ok()
    );
    let iat_future = iat_codec
        .encode(&serde_json::json!({ "iat": 1_900_000_000u64 + 61 }))
        .unwrap();
    assert!(matches!(
        iat_codec.decode_at::<JsonValue>(&iat_future, 1_900_000_000),
        Err(JwtError::InvalidClaim { claim: "iat" })
    ));
    let iat_zero = iat_codec.encode(&serde_json::json!({ "iat": 0 })).unwrap();
    assert!(matches!(
        iat_codec.decode_at::<JsonValue>(&iat_zero, u64::MAX),
        Err(JwtError::InvalidClaim { claim: "iat" })
    ));
    let iat_bad = iat_codec
        .encode(&serde_json::json!({ "iat": "not-a-timestamp" }))
        .unwrap();
    assert!(matches!(
        iat_codec.decode_at::<JsonValue>(&iat_bad, 1_900_000_000),
        Err(JwtError::InvalidClaim { claim: "iat" })
    ));

    // 4. exp 加法溢出。
    let exp_overflow = exp_codec
        .encode(&serde_json::json!({ "exp": u64::MAX }))
        .unwrap();
    assert!(matches!(
        exp_codec.decode_at::<JsonValue>(&exp_overflow, 1),
        Err(JwtError::InvalidClaim { claim: "exp" })
    ));
}

#[test]
fn audience_issuer_subject_and_single_pass_serde_types_work_together() {
    let validation = JwtValidation::new()
        .with_require_exp(false)
        .with_require_aud(true)
        .with_audiences(["service-a", "service-b"])
        .unwrap()
        .with_require_iss(true)
        .with_issuer("issuer-a")
        .unwrap()
        .with_require_sub(true)
        .with_subject("user-a")
        .unwrap();
    let codec = hmac_codec(validation);

    #[derive(Debug, Deserialize, Serialize, PartialEq)]
    enum Role {
        Admin,
        Scoped(String),
        Pair(u32, bool),
        Detailed { level: u8, tag: String },
    }

    #[derive(Debug, Deserialize, Serialize, PartialEq)]
    struct Wrapper(RichClaims);

    #[derive(Debug, Deserialize, Serialize, PartialEq)]
    struct RichClaims {
        aud: Vec<String>,
        iss: String,
        sub: String,
        wide_u: [u128; 2],
        wide_i: i128,
        role: Role,
        counts: HashMap<u32, String>,
        flags: HashMap<bool, u8>,
        chars: HashMap<char, u8>,
    }

    let mut counts = HashMap::new();
    counts.insert(7, "seven".to_owned());
    let mut flags = HashMap::new();
    flags.insert(true, 1);
    let mut chars = HashMap::new();
    chars.insert('z', 9);

    let rich = RichClaims {
        aud: vec!["other".to_owned(), "service-b".to_owned()],
        iss: "issuer-a".to_owned(),
        sub: "user-a".to_owned(),
        wide_u: [u128::from(u64::MAX) + 1, u128::MAX],
        wide_i: i128::MIN,
        role: Role::Detailed {
            level: 3,
            tag: "ops".to_owned(),
        },
        counts,
        flags,
        chars,
    };

    let token = codec.encode(&rich).unwrap();
    assert_eq!(codec.decode::<RichClaims>(&token).unwrap(), rich);
    assert_eq!(codec.decode::<Wrapper>(&token).unwrap(), Wrapper(rich));
    assert!(codec.decode::<Option<JsonValue>>(&token).unwrap().is_some());

    // 测试其它枚举变体（Unit / Newtype / Tuple）、TupleStruct、Option::None、有符号键与枚举键。
    let loose = hmac_codec(JwtValidation::new().with_require_exp(false));
    #[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
    enum KeyKind {
        Alpha,
        Beta,
    }
    #[derive(Debug, Deserialize, Serialize, PartialEq)]
    struct PairBox(i64, f64);
    #[derive(Debug, Deserialize, Serialize, PartialEq)]
    struct ExtraTypes {
        role: Role,
        pair: PairBox,
        missing: Option<String>,
        present: Option<String>,
        signed_keys: HashMap<i64, u8>,
        enum_keys: HashMap<KeyKind, u8>,
    }
    let mut signed_keys = HashMap::new();
    signed_keys.insert(-7, 2);
    let mut enum_keys = HashMap::new();
    enum_keys.insert(KeyKind::Alpha, 1);
    for role in [
        Role::Admin,
        Role::Scoped("rw".to_owned()),
        Role::Pair(4, true),
    ] {
        let payload = ExtraTypes {
            role,
            pair: PairBox(-12, 3.25),
            missing: None,
            present: Some("yes".to_owned()),
            signed_keys: signed_keys.clone(),
            enum_keys: enum_keys.clone(),
        };
        let t = loose.encode(&payload).unwrap();
        assert_eq!(loose.decode::<ExtraTypes>(&t).unwrap(), payload);
    }

    // 校验 aud / iss / sub 的各种失败分支。
    let wrong_aud = codec
        .encode(&serde_json::json!({"aud": ["other"], "iss": "issuer-a", "sub": "user-a"}))
        .unwrap();
    assert!(matches!(
        codec.decode::<JsonValue>(&wrong_aud),
        Err(JwtError::InvalidClaim { claim: "aud" })
    ));
    let single_aud_mismatch = codec
        .encode(&serde_json::json!({"aud": "other", "iss": "issuer-a", "sub": "user-a"}))
        .unwrap();
    assert!(matches!(
        codec.decode::<JsonValue>(&single_aud_mismatch),
        Err(JwtError::InvalidClaim { claim: "aud" })
    ));
    let iss_array = codec
        .encode(&serde_json::json!({"aud": "service-a", "iss": ["issuer-a"], "sub": "user-a"}))
        .unwrap();
    assert!(matches!(
        codec.decode::<JsonValue>(&iss_array),
        Err(JwtError::InvalidClaim { claim: "iss" })
    ));
    let wrong_iss = codec
        .encode(&serde_json::json!({"aud": "service-a", "iss": "Issuer-A", "sub": "user-a"}))
        .unwrap();
    assert!(matches!(
        codec.decode::<JsonValue>(&wrong_iss),
        Err(JwtError::InvalidClaim { claim: "iss" })
    ));
    let missing_sub = codec
        .encode(&serde_json::json!({"aud": "service-a", "iss": "issuer-a"}))
        .unwrap();
    assert!(matches!(
        codec.decode::<JsonValue>(&missing_sub),
        Err(JwtError::MissingRequiredClaim { claim: "sub" })
    ));
    let wrong_sub = codec
        .encode(&serde_json::json!({"aud": "service-a", "iss": "issuer-a", "sub": "User-A"}))
        .unwrap();
    assert!(matches!(
        codec.decode::<JsonValue>(&wrong_sub),
        Err(JwtError::InvalidClaim { claim: "sub" })
    ));
    let empty_aud = loose.encode(&serde_json::json!({"aud": []})).unwrap();
    assert!(matches!(
        loose.decode::<JsonValue>(&empty_aud),
        Err(JwtError::InvalidClaim { claim: "aud" })
    ));
    let oversized_aud = loose
        .encode(&serde_json::json!({
            "aud": (0..33).map(|i| format!("a-{i}")).collect::<Vec<_>>()
        }))
        .unwrap();
    assert!(matches!(
        loose.decode::<JsonValue>(&oversized_aud),
        Err(JwtError::InvalidClaim { claim: "aud" })
    ));
}

#[test]
fn early_stopping_deserializer_and_error_priority_are_preserved() {
    // 1. 自定义 Deserialize 读完第一个键即提前返回，剩余顶层标准声明与预算仍必须被校验。
    #[derive(Debug)]
    struct EarlyStop {
        first_key: String,
    }

    impl<'de> Deserialize<'de> for EarlyStop {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct EarlyVisitor;
            impl<'de> Visitor<'de> for EarlyVisitor {
                type Value = EarlyStop;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("object")
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let key: String = map.next_key()?.ok_or_else(|| de::Error::custom("empty"))?;
                    let _: JsonValue = map.next_value()?;
                    Ok(EarlyStop { first_key: key })
                }
            }
            deserializer.deserialize_map(EarlyVisitor)
        }
    }

    let codec = hmac_codec(JwtValidation::new());
    let expired_token = codec
        .encode(&serde_json::json!({ "a": 1, "exp": 100u64 }))
        .unwrap();
    assert!(matches!(
        codec.decode_at::<EarlyStop>(&expired_token, 1_000),
        Err(JwtError::InvalidClaim { claim: "exp" })
    ));

    let valid_token = codec
        .encode(&serde_json::json!({ "a": 1, "exp": 2_000u64 }))
        .unwrap();
    assert_eq!(
        codec
            .decode_at::<EarlyStop>(&valid_token, 1_000)
            .unwrap()
            .first_key,
        "a"
    );

    // 2. 宽整数 exp 搭配无法反序列化 JSON 对象的目标类型 String：错误优先级必须为 验签 > 标准声明 > 业务类型。
    #[derive(Serialize)]
    struct WideDate {
        exp: u128,
    }
    let wide_token = codec.encode(&WideDate { exp: u128::MAX }).unwrap();
    assert!(matches!(
        codec.decode_at::<String>(&wide_token, 1),
        Err(JwtError::InvalidClaim { claim: "exp" })
    ));
    let wrong_key_token = jsonwebtoken::encode(
        &BackendHeader::new(BackendAlgorithm::HS256),
        &WideDate { exp: u128::MAX },
        &BackendEncodingKey::from_secret(&[0x22; 32]).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        codec.decode_at::<String>(&wrong_key_token, 1),
        Err(JwtError::InvalidToken { segment: "token" })
    ));
}

#[test]
fn encode_serializes_once_and_enforces_size_and_duplicate_key_budgets() {
    struct CountingClaims<'a>(&'a AtomicUsize);
    impl Serialize for CountingClaims<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            self.0.fetch_add(1, Ordering::Relaxed);
            let mut map = serializer.serialize_map(Some(1))?;
            map.serialize_entry("exp", &2_000_000_000u64)?;
            map.end()
        }
    }

    struct DuplicateClaims;
    impl Serialize for DuplicateClaims {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut map = serializer.serialize_map(Some(2))?;
            map.serialize_entry("exp", &2_000_000_000u64)?;
            map.serialize_entry("exp", &2_000_000_000u64)?;
            map.end()
        }
    }

    let codec = hmac_codec(JwtValidation::new().with_require_exp(false));
    let counter = AtomicUsize::new(0);
    assert!(codec.encode(&CountingClaims(&counter)).is_ok());
    assert_eq!(counter.load(Ordering::Relaxed), 1);
    assert!(matches!(
        codec.encode(&DuplicateClaims),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));

    // 恰好 32 KiB 通过，32 KiB + 1 返回 ClaimsTooLarge。
    let exact_value = serde_json::json!({ "data": "x".repeat(32 * 1024 - 11) });
    assert_eq!(serde_json::to_vec(&exact_value).unwrap().len(), 32 * 1024);
    let exact_token = codec.encode(&exact_value).unwrap();
    assert!(codec.decode::<JsonValue>(&exact_token).is_ok());

    let oversized_value = serde_json::json!({ "data": "x".repeat(32 * 1024 - 10) });
    assert!(matches!(
        codec.encode(&oversized_value),
        Err(JwtError::ClaimsTooLarge { limit: 32768, .. })
    ));

    // 256 成员 / 数组元素通过，257 拒绝。
    let mut ok_members = JsonMap::new();
    for i in 0..256 {
        ok_members.insert(format!("k{i}"), JsonValue::Null);
    }
    assert!(codec.encode(&JsonValue::Object(ok_members.clone())).is_ok());
    ok_members.insert("k256".to_owned(), JsonValue::Null);
    assert!(matches!(
        codec.encode(&JsonValue::Object(ok_members)),
        Err(JwtError::InvalidToken { segment: "claims" })
    ));
}

#[test]
fn key_and_config_validation_rules_hold_across_all_families() {
    assert!(matches!(
        JwtSigningKey::from_hmac_secret([]),
        Err(JwtError::InvalidKey {
            kind: "hmac_secret"
        })
    ));
    assert!(matches!(
        JwtVerificationKey::from_hmac_secret(vec![0u8; 4097]),
        Err(JwtError::InvalidKey {
            kind: "hmac_secret"
        })
    ));
    for length in [0, 31, 33] {
        assert!(matches!(
            JwtVerificationKey::from_ed_der(vec![0u8; length]),
            Err(JwtError::UnsupportedKeyFormat {
                kind: "ed_public_der"
            })
        ));
    }
    assert!(JwtVerificationKey::from_ed_der([0u8; 32]).is_ok());
    assert!(matches!(
        JwtSigningKey::from_rsa_der(vec![0u8; 128 * 1024 + 1]),
        Err(JwtError::InvalidConfig { field: "key_size" })
    ));

    // PEM 标签角色校验。
    assert!(matches!(
        JwtSigningKey::from_rsa_pem(
            b"-----BEGIN RSA PUBLIC KEY-----\nno\n-----END RSA PUBLIC KEY-----"
        ),
        Err(JwtError::InvalidKey { kind: "rsa_pem" })
    ));
    assert!(matches!(
        JwtVerificationKey::from_rsa_pem(
            b"-----BEGIN RSA PRIVATE KEY-----\nno\n-----END RSA PRIVATE KEY-----"
        ),
        Err(JwtError::InvalidKey { kind: "rsa_pem" })
    ));
    assert!(matches!(
        JwtSigningKey::from_ec_pem(
            b"-----BEGIN EC PRIVATE KEY-----\nno\n-----END EC PRIVATE KEY-----"
        ),
        Err(JwtError::InvalidKey { kind: "ec_pem" })
    ));
    assert!(matches!(
        JwtSigningKey::from_ed_pem(b"-----BEGIN PUBLIC KEY-----\nno\n-----END PUBLIC KEY-----"),
        Err(JwtError::InvalidKey { kind: "ed_pem" })
    ));

    // 双侧密钥缺失、跨族错配、弱 HMAC 密钥长度。
    assert!(matches!(
        JwtConfig::new(JwtAlgorithm::Hs256, None, None, JwtValidation::new()),
        Err(JwtError::InvalidConfig { field: "keys" })
    ));
    assert!(matches!(
        JwtCodec::signer(
            JwtAlgorithm::Rs256,
            JwtSigningKey::from_hmac_secret([0u8; 32]).unwrap()
        ),
        Err(JwtError::InvalidKey {
            kind: "signing_algorithm_key"
        })
    ));
    assert!(matches!(
        JwtCodec::signer(
            JwtAlgorithm::Hs512,
            JwtSigningKey::from_hmac_secret([0u8; 63]).unwrap()
        ),
        Err(JwtError::InvalidKey {
            kind: "hmac_secret_length"
        })
    ));
    assert!(matches!(
        JwtCodec::verifier(
            JwtAlgorithm::Hs384,
            JwtVerificationKey::from_hmac_secret([0u8; 47]).unwrap(),
            JwtValidation::new()
        ),
        Err(JwtError::InvalidKey {
            kind: "hmac_secret_length"
        })
    ));

    // EC 跨曲线拒绝 + PKCS#8 AlgorithmIdentifier 优先于标量字节中的偶然 OID。
    let p256_priv = JwtSigningKey::from_ec_pem(fixture("ec256_private.pem").as_bytes()).unwrap();
    assert!(matches!(
        JwtCodec::signer(JwtAlgorithm::Es384, p256_priv),
        Err(JwtError::InvalidKey { kind: "ec_curve" })
    ));
    let p384_priv = JwtSigningKey::from_ec_pem(fixture("ec384_private.pem").as_bytes()).unwrap();
    assert!(matches!(
        JwtCodec::signer(JwtAlgorithm::Es256, p384_priv),
        Err(JwtError::InvalidKey { kind: "ec_curve" })
    ));

    let mut p384_der_with_p256_oid_in_scalar = vec![
        0x30, 0x4e, 0x02, 0x01, 0x00, 0x30, 0x10, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02,
        0x01, 0x06, 0x05, 0x2b, 0x81, 0x04, 0x00, 0x22, 0x04, 0x37, 0x30, 0x35, 0x02, 0x01, 0x01,
        0x04, 0x30, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
    ];
    p384_der_with_p256_oid_in_scalar.resize(80, 0);
    assert!(
        JwtCodec::signer(
            JwtAlgorithm::Es256,
            JwtSigningKey::from_ec_der(&p384_der_with_p256_oid_in_scalar).unwrap()
        )
        .is_err()
    );
    let es384_signer = JwtCodec::signer(
        JwtAlgorithm::Es384,
        JwtSigningKey::from_ec_der(&p384_der_with_p256_oid_in_scalar).unwrap(),
    )
    .unwrap();
    assert_eq!(
        es384_signer
            .encode(&serde_json::json!({"sub": "curve", "exp": 4_000_000_000u64}))
            .unwrap()
            .split('.')
            .count(),
        3
    );

    // RSA 公钥 DER 不能作为签名密钥。
    let rsa_pub_der = BackendDecodingKey::from_rsa_pem(fixture("rsa_public.pem").as_bytes())
        .unwrap()
        .try_get_as_bytes()
        .unwrap()
        .to_vec();
    assert!(matches!(
        JwtCodec::signer(
            JwtAlgorithm::Rs256,
            JwtSigningKey::from_rsa_der(rsa_pub_der).unwrap()
        ),
        Err(JwtError::InvalidKey {
            kind: "signing_key_role"
        })
    ));

    // RSA 模数 < 2048 bit 拒绝（3 + 132 + 5 = 140 = 0x8c 字节）。
    let mut small_rsa = vec![0x30, 0x81, 0x8c, 0x02, 0x01, 0x00, 0x02, 0x81, 0x81, 0x00];
    small_rsa.extend_from_slice(&[0x80; 128]);
    small_rsa.extend_from_slice(&[0x02, 0x03, 0x01, 0x00, 0x01]);
    assert!(matches!(
        JwtCodec::signer(
            JwtAlgorithm::Rs256,
            JwtSigningKey::from_rsa_der(small_rsa).unwrap()
        ),
        Err(JwtError::InvalidKey {
            kind: "rsa_modulus_bits"
        })
    ));

    // 延迟校验的非法 RSA / EC DER 在 encode / decode 阶段正确分类。
    let bad_rsa_verifier = JwtCodec::verifier(
        JwtAlgorithm::Rs256,
        JwtVerificationKey::from_rsa_der([0x01, 0x02, 0x03]).unwrap(),
        JwtValidation::new().with_require_exp(false),
    )
    .unwrap();
    assert!(matches!(
        bad_rsa_verifier.decode::<JsonValue>("eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.e30.AA"),
        Err(JwtError::UnsupportedKeyFormat {
            kind: "verification_key"
        })
    ));

    let bad_ec_verifier = JwtCodec::verifier(
        JwtAlgorithm::Es256,
        JwtVerificationKey::from_ec_der([0x04, 0x01, 0x02]).unwrap(),
        JwtValidation::new().with_require_exp(false),
    )
    .unwrap();
    assert!(matches!(
        bad_ec_verifier.decode::<JsonValue>("eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiJ9.e30.AA"),
        Err(JwtError::UnsupportedKeyFormat {
            kind: "verification_key"
        })
    ));

    let bad_rsa_signer = JwtCodec::signer(
        JwtAlgorithm::Rs256,
        JwtSigningKey::from_rsa_der([0x30, 0x03, 0x02, 0x01, 0x00]).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        bad_rsa_signer.encode(&serde_json::json!({"sub": "a"})),
        Err(JwtError::UnsupportedKeyFormat {
            kind: "signing_key"
        })
    ));

    // Validation builder 参数约束。
    assert!(matches!(
        JwtValidation::new().with_audience(""),
        Err(JwtError::InvalidConfig { field: "audience" })
    ));
    assert!(matches!(
        JwtValidation::new().with_issuers(["dup", "dup"]),
        Err(JwtError::InvalidConfig { field: "issuers" })
    ));
    assert!(matches!(
        JwtValidation::new().with_subject("bad\nsubject"),
        Err(JwtError::InvalidConfig { field: "subject" })
    ));
    assert!(matches!(
        JwtValidation::new().with_leeway(86_401),
        Err(JwtError::InvalidConfig { field: "leeway" })
    ));
    assert!(matches!(
        JwtValidation::new().with_audiences((0..33).map(|i| format!("aud-{i}"))),
        Err(JwtError::InvalidConfig { field: "audience" })
    ));
}

#[test]
fn error_meta_and_full_redaction_contracts_hold() {
    let cases = [
        (
            JwtError::InvalidConfig { field: "keys" },
            ErrorCategory::Config,
            "jwt_invalid_config",
        ),
        (
            JwtError::InvalidKey { kind: "rsa_pem" },
            ErrorCategory::Config,
            "jwt_invalid_key",
        ),
        (
            JwtError::UnsupportedKeyFormat {
                kind: "signing_key",
            },
            ErrorCategory::Config,
            "jwt_unsupported_key_format",
        ),
        (
            JwtError::MissingSigningKey,
            ErrorCategory::Config,
            "jwt_missing_signing_key",
        ),
        (
            JwtError::MissingVerificationKey,
            ErrorCategory::Config,
            "jwt_missing_verification_key",
        ),
        (
            JwtError::TokenTooLarge {
                length: 70_000,
                limit: 65_536,
            },
            ErrorCategory::InvalidInput,
            "jwt_token_too_large",
        ),
        (
            JwtError::ClaimsTooLarge {
                length: 40_000,
                limit: 32_768,
            },
            ErrorCategory::InvalidInput,
            "jwt_claims_too_large",
        ),
        (
            JwtError::InvalidHeader { field: "alg" },
            ErrorCategory::Auth,
            "jwt_invalid_header",
        ),
        (
            JwtError::InvalidClaim { claim: "exp" },
            ErrorCategory::Auth,
            "jwt_invalid_claim",
        ),
        (
            JwtError::MissingRequiredClaim { claim: "sub" },
            ErrorCategory::Auth,
            "jwt_missing_required_claim",
        ),
        (
            JwtError::InvalidToken { segment: "token" },
            ErrorCategory::Auth,
            "jwt_invalid_token",
        ),
    ];

    for (error, expected_category, expected_code) in cases {
        assert_eq!(error.category(), expected_category);
        assert_eq!(error.error_code(), expected_code);
        assert!(!error.is_retryable());
        assert!(!error.is_timeout());
        assert!(error.source().is_none());
        assert!(!error.to_string().is_empty());
        assert!(!format!("{error:?}").is_empty());
    }

    // 哨兵密钥、allowlist 与令牌绝不泄露于 Display/Debug/Error 中。
    let sentinel_secret = "SENTINEL_JWT_SECRET_MATERIAL_9876543210";
    let sentinel_sub = "SENTINEL_SUBJECT_VALUE";
    let sentinel_token = "SENTINEL_RAW_TOKEN.PAYLOAD.SIGNATURE";

    let key = JwtSigningKey::from_hmac_secret(sentinel_secret.as_bytes()).unwrap();
    let ver = JwtVerificationKey::from_hmac_secret(sentinel_secret.as_bytes()).unwrap();
    let val = JwtValidation::new()
        .with_subject(sentinel_sub)
        .unwrap()
        .with_issuer("SENTINEL_ISSUER")
        .unwrap();
    let key_dbg = format!("{key:?} {key}");
    let ver_dbg = format!("{ver:?} {ver}");
    let val_dbg = format!("{val:?} {val}");
    assert!(!key_dbg.contains(sentinel_secret));
    assert!(!ver_dbg.contains(sentinel_secret));
    assert!(!val_dbg.contains(sentinel_sub));
    assert!(!val_dbg.contains("SENTINEL_ISSUER"));

    let config = JwtConfig::new(JwtAlgorithm::Hs256, Some(key), Some(ver), val).unwrap();
    let cfg_text = format!("{config:?} {config}");
    assert!(!cfg_text.contains(sentinel_secret));
    assert!(!cfg_text.contains(sentinel_sub));

    let codec = JwtCodec::new(config);
    let codec_text = format!("{codec:?} {codec}");
    assert!(!codec_text.contains(sentinel_secret));
    assert!(!codec_text.contains(sentinel_sub));

    let err = codec.decode::<JsonValue>(sentinel_token).unwrap_err();
    let err_text = format!("{err:?} {err}");
    assert!(!err_text.contains(sentinel_token));
    assert!(err.source().is_none());
}

#[cfg(feature = "global")]
#[test]
fn global_cell_supports_scoped_isolation_replace_take_and_concurrent_init() {
    use std::sync::Barrier;

    use axutils_jwt::{GlobalError, global};

    let make_codec = |byte: u8| {
        JwtCodec::duplex(
            JwtAlgorithm::Hs256,
            JwtSigningKey::from_hmac_secret([byte; 32]).unwrap(),
            JwtVerificationKey::from_hmac_secret([byte; 32]).unwrap(),
            JwtValidation::new().with_require_exp(false),
        )
        .unwrap()
    };

    // 1. 线程局部 with_scoped 隔离（嵌套 + 跨线程独立），无需触碰进程级全局槽。
    global().with_scoped(make_codec(0xA1), || {
        let outer = global().get().unwrap();
        let outer_token = outer.encode(&serde_json::json!({"sub": "outer"})).unwrap();

        global().with_scoped(make_codec(0xB2), || {
            let inner = global().get().unwrap();
            let inner_token = inner.encode(&serde_json::json!({"sub": "inner"})).unwrap();
            assert!(inner.decode::<JsonValue>(&outer_token).is_err());
            assert_eq!(
                inner.decode::<JsonValue>(&inner_token).unwrap()["sub"],
                "inner"
            );
        });

        let restored = global().get().unwrap();
        assert_eq!(
            restored.decode::<JsonValue>(&outer_token).unwrap()["sub"],
            "outer"
        );
    });

    // 2. 进程级全局槽完整生命周期：未初始化 -> 多线程并发 init 单赢家 -> replace -> take 清理。
    let _ = global().take();
    assert!(!global().is_initialized());
    assert!(matches!(global().get(), Err(GlobalError::NotInitialized)));

    let barrier = Arc::new(Barrier::new(3));
    let b1 = Arc::clone(&barrier);
    let t1 = thread::spawn(move || {
        b1.wait();
        global().init(make_codec(0x11))
    });
    let b2 = Arc::clone(&barrier);
    let t2 = thread::spawn(move || {
        b2.wait();
        global().init(make_codec(0x22))
    });
    barrier.wait();
    let results = [t1.join().unwrap(), t2.join().unwrap()];
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Err(GlobalError::AlreadyInitialized)))
            .count(),
        1
    );
    assert!(global().is_initialized());

    // 热替换新密钥并卸载恢复干净状态。
    let old = global().replace(make_codec(0x33));
    assert!(old.is_some());
    let active = global().get().unwrap();
    let tok = active
        .encode(&serde_json::json!({"sub": "replaced"}))
        .unwrap();
    assert_eq!(active.decode::<JsonValue>(&tok).unwrap()["sub"], "replaced");

    let taken = global().take();
    assert!(taken.is_some());
    assert!(!global().is_initialized());
}

#[cfg(feature = "tracing")]
#[test]
fn tracing_events_emit_redacted_metadata_only() {
    use std::{
        collections::BTreeMap,
        sync::Mutex,
        thread::{self, ThreadId},
    };

    use tracing::{
        Event, Level, Metadata, Subscriber,
        field::{Field, Visit},
        span, subscriber,
    };

    #[derive(Clone, Debug)]
    struct CapturedEvent {
        target: String,
        level: Level,
        fields: BTreeMap<String, String>,
    }

    struct FieldRecorder<'a> {
        fields: &'a mut BTreeMap<String, String>,
    }

    impl Visit for FieldRecorder<'_> {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.fields
                .insert(field.name().to_owned(), value.to_owned());
        }

        fn record_u64(&mut self, field: &Field, value: u64) {
            self.fields
                .insert(field.name().to_owned(), value.to_string());
        }

        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.fields
                .insert(field.name().to_owned(), format!("{value:?}"));
        }
    }

    struct ThreadFilteredSubscriber {
        owner: ThreadId,
        events: Arc<Mutex<Vec<CapturedEvent>>>,
    }

    impl Subscriber for ThreadFilteredSubscriber {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.level() <= &Level::DEBUG
        }

        fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }

        fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}

        fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}

        fn event(&self, event: &Event<'_>) {
            if thread::current().id() != self.owner {
                return;
            }
            let mut fields = BTreeMap::new();
            event.record(&mut FieldRecorder {
                fields: &mut fields,
            });
            self.events.lock().unwrap().push(CapturedEvent {
                target: event.metadata().target().to_owned(),
                level: *event.metadata().level(),
                fields,
            });
        }

        fn enter(&self, _span: &span::Id) {}

        fn exit(&self, _span: &span::Id) {}
    }

    let events = Arc::new(Mutex::new(Vec::new()));
    let sub = ThreadFilteredSubscriber {
        owner: thread::current().id(),
        events: Arc::clone(&events),
    };
    subscriber::set_global_default(sub).expect("install test global subscriber once");

    #[derive(Debug, Deserialize, Serialize)]
    struct TracingOnlyClaims {
        sub: String,
    }

    let sentinel_secret = "TRACING_SENTINEL_SECRET_KEY_1234567890";
    let sentinel_sub = "TRACING_SENTINEL_USER_SUBJECT";
    let codec = JwtCodec::duplex(
        JwtAlgorithm::Hs256,
        JwtSigningKey::from_hmac_secret(sentinel_secret.as_bytes()).unwrap(),
        JwtVerificationKey::from_hmac_secret(sentinel_secret.as_bytes()).unwrap(),
        JwtValidation::new().with_require_exp(false),
    )
    .unwrap();
    let verifier_only = JwtCodec::verifier(
        JwtAlgorithm::Hs256,
        JwtVerificationKey::from_hmac_secret(sentinel_secret.as_bytes()).unwrap(),
        JwtValidation::new().with_require_exp(false),
    )
    .unwrap();

    let token = codec
        .encode(&TracingOnlyClaims {
            sub: sentinel_sub.to_owned(),
        })
        .unwrap();
    let decoded: TracingOnlyClaims = codec.decode(&token).unwrap();
    assert_eq!(decoded.sub, sentinel_sub);
    let _ = codec.decode::<TracingOnlyClaims>("SENTINEL_BAD_TOKEN.A.B");
    let _ = verifier_only.encode(&TracingOnlyClaims {
        sub: sentinel_sub.to_owned(),
    });

    let captured = events.lock().unwrap();
    assert_eq!(captured.len(), 4, "captured = {captured:?}");

    assert_eq!(captured[0].target, "axutils::jwt");
    assert_eq!(captured[0].level, Level::DEBUG);
    assert_eq!(
        captured[0].fields.get("operation").map(String::as_str),
        Some("encode")
    );
    assert_eq!(
        captured[0].fields.get("outcome").map(String::as_str),
        Some("success")
    );
    assert!(captured[0].fields.contains_key("duration_ms"));

    assert_eq!(captured[1].target, "axutils::jwt");
    assert_eq!(captured[1].level, Level::DEBUG);
    assert_eq!(
        captured[1].fields.get("operation").map(String::as_str),
        Some("decode")
    );
    assert_eq!(
        captured[1].fields.get("outcome").map(String::as_str),
        Some("success")
    );

    assert_eq!(captured[2].target, "axutils::jwt");
    assert_eq!(captured[2].level, Level::WARN);
    assert_eq!(
        captured[2].fields.get("operation").map(String::as_str),
        Some("decode")
    );
    assert_eq!(
        captured[2].fields.get("outcome").map(String::as_str),
        Some("error")
    );
    assert_eq!(
        captured[2].fields.get("error_category").map(String::as_str),
        Some("auth")
    );
    assert_eq!(
        captured[2].fields.get("error_code").map(String::as_str),
        Some("jwt_invalid_header")
    );

    assert_eq!(captured[3].target, "axutils::jwt");
    assert_eq!(captured[3].level, Level::WARN);
    assert_eq!(
        captured[3].fields.get("operation").map(String::as_str),
        Some("encode")
    );
    assert_eq!(
        captured[3].fields.get("outcome").map(String::as_str),
        Some("error")
    );
    assert_eq!(
        captured[3].fields.get("error_category").map(String::as_str),
        Some("config")
    );
    assert_eq!(
        captured[3].fields.get("error_code").map(String::as_str),
        Some("jwt_missing_signing_key")
    );

    let rendered = format!("{captured:?}");
    assert!(!rendered.contains(sentinel_secret));
    assert!(!rendered.contains(sentinel_sub));
    assert!(!rendered.contains("SENTINEL_BAD_TOKEN"));
}

#[test]
fn verify_dynamic_validation_and_capability_queries_work() {
    let secret = [0x33u8; 32];
    let signer_only = JwtCodec::signer(
        JwtAlgorithm::Hs256,
        JwtSigningKey::from_hmac_secret(secret).unwrap(),
    )
    .unwrap();
    assert!(signer_only.can_sign());
    assert!(!signer_only.can_verify());

    let verifier_only = JwtCodec::verifier(
        JwtAlgorithm::Hs256,
        JwtVerificationKey::from_hmac_secret(secret).unwrap(),
        JwtValidation::new(),
    )
    .unwrap();
    assert!(!verifier_only.can_sign());
    assert!(verifier_only.can_verify());

    let duplex = JwtCodec::duplex(
        JwtAlgorithm::Hs256,
        JwtSigningKey::from_hmac_secret(secret).unwrap(),
        JwtVerificationKey::from_hmac_secret(secret).unwrap(),
        JwtValidation::new(),
    )
    .unwrap();
    assert!(duplex.can_sign());
    assert!(duplex.can_verify());

    let token = duplex
        .encode(&serde_json::json!({
            "exp": 4_000_000_000u64,
            "aud": "admin-api",
            "sub": "u-42",
        }))
        .unwrap();

    // 纯验签不分配业务载荷。
    duplex.verify(&token).unwrap();
    duplex.verify_at(&token, 3_999_999_999).unwrap();
    assert!(matches!(
        duplex.verify_at(&token, 4_000_001_000),
        Err(JwtError::InvalidClaim { claim: "exp" })
    ));

    // 按请求动态覆盖校验规则，无需重建密钥或 JwtCodec。
    let admin_rule = JwtValidation::new()
        .with_require_aud(true)
        .with_audience("admin-api")
        .unwrap();
    let claims: JsonValue = duplex.decode_with_validation(&token, &admin_rule).unwrap();
    assert_eq!(claims["sub"], "u-42");

    let other_rule = JwtValidation::new()
        .with_require_aud(true)
        .with_audience("public-api")
        .unwrap();
    assert!(matches!(
        duplex.decode_at_with_validation::<JsonValue>(&token, 3_999_999_000, &other_rule),
        Err(JwtError::InvalidClaim { claim: "aud" })
    ));
}
