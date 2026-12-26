# JWS 令牌签发与验签示例（`axutils::jwt`）

`axutils::jwt` 支持 12 种固定 JWS 算法，强制**先验签、后单遍有界解码载荷**，并提供可注入的
`Clock` 与 `decode_at` 用于确定性边界校验，同时通过 `GlobalCell` 提供可隔离的 `global()`。

## 使用 `JwtCodec::duplex`、`decode_at` 与 `global().with_scoped`

<!-- axutils-example: features=[jwt] deps=[serde:derive] -->

```rust
use axutils::jwt::{
    JwtAlgorithm, JwtCodec, JwtSigningKey, JwtValidation, JwtVerificationKey, global,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Claims {
    sub: String,
    exp: u64,
}

fn main() {
    let secret = [0x42_u8; 32];
    let validation = JwtValidation::new()
        .with_issuer("axutils-demo")
        .unwrap()
        .with_audience("api")
        .unwrap()
        .with_leeway(30)
        .unwrap();

    let codec = JwtCodec::duplex(
        JwtAlgorithm::Hs256,
        JwtSigningKey::from_hmac_secret(secret).unwrap(),
        JwtVerificationKey::from_hmac_secret(secret).unwrap(),
        validation,
    )
    .unwrap();

    let claims = Claims {
        sub: String::from("user-1"),
        exp: 2_000_000_000,
    };

    // 使用作用域覆盖，避免污染全局状态。
    global().with_scoped(codec.clone(), || {
        let active = global().get().unwrap();
        let token = active.encode(&claims).unwrap();
        let decoded: Claims = active.decode_at(&token, 1_999_999_900).unwrap();
        assert_eq!(decoded, claims);
    });
}
```
