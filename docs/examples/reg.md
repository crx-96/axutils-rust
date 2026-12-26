# 邮箱与手机号格式校验 (`axutils::text::validate`)

4.0 彻底移除了 `regex` 依赖：
- 默认零外部依赖直接提供 `is_email`、`is_email_strict` 与 `is_phone_cn`；
- 启用 `phone-validation` feature 后额外导出基于 `phonenumber` 与 32B 栈缓冲的严格 E.164 国际手机号校验 `is_phone`。

## 零依赖邮箱与大陆手机号校验

<!-- axutils-example: features=[] -->
```rust
use axutils::text::validate;

fn main() {
    assert!(validate::is_email("user@example.com"));
    assert!(validate::is_email_strict("user@sub.example.com"));
    assert!(!validate::is_email_strict("用户@example.com"));
    assert!(validate::is_phone_cn("13812345678"));
    assert!(!validate::is_phone_cn("12812345678"));
}
```

## 国际 E.164 手机号校验

<!-- axutils-example: features=[phone-validation] -->
```rust
use axutils::text::validate;

fn main() {
    assert!(validate::is_phone("+8613812345678"));
    assert!(!validate::is_phone("13812345678"));
    assert!(!validate::is_phone("+86 13812345678"));
}
```
