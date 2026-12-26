# 随机字符串与数值采样 (`axutils::text::random` / `axutils::crypto::random`)

`axutils` 将非密码学伪随机与密码学 CSPRNG 安全随机明确分离：
- 常规测试数据与临时标识：启用 `rand` feature，使用 `axutils::text::random`；
- 密钥、会话令牌等安全敏感场景：启用 `secure-random` feature，使用 `axutils::crypto::random`（基于 `getrandom`）。

## 非密码学随机字符串与区间采样

<!-- axutils-example: features=[rand] -->
```rust
use axutils::text::random::{self, LetterCase};

fn main() {
    let digits = random::numeric_string(12).expect("numeric string");
    let letters = random::alphabetic_string(8, LetterCase::Upper).expect("alphabetic string");
    let token = random::alphanumeric_string(16).expect("alphanumeric string");
    let int_val = random::integer(1..=100).expect("integer sample");
    let float_val = random::float(-1.0..=1.0).expect("float sample");

    assert_eq!(digits.len(), 12);
    assert_eq!(letters.len(), 8);
    assert_eq!(token.len(), 16);
    assert!((1..=100).contains(&int_val));
    assert!((-1.0..=1.0).contains(&float_val));
}
```

## 密码学安全随机字节

<!-- axutils-example: features=[secure-random] -->
```rust
use axutils::crypto::{secure_random_bytes, secure_random_hex};

fn main() {
    let key = secure_random_bytes(32).expect("CSPRNG bytes");
    let nonce_hex = secure_random_hex(16).expect("CSPRNG hex");
    assert_eq!(key.len(), 32);
    assert_eq!(nonce_hex.len(), 32);
}
```
