# 密码学与安全随机示例（`axutils::crypto`）

4.0 将纯密码学能力独立为 `axutils::crypto`（复用 `axutils::codec` 的 Hex/Base64/TextEncoding）：

- `aes`：构造期预展开 6 变体轮密钥的 `AesCipher`（AES-128/192/256 × GCM / CBC-PKCS7），
  100% 兼容 3.x 二进制密文容器格式，析构自动清零轮密钥与 GHASH 表；
- `aes` + `base64`：额外提供 `encrypt_base64` / `decrypt_base64`；
- `md5`：遗留系统非对抗性校验用 MD5 摘要；
- `secure-random`：基于操作系统 CSPRNG 与栈零化缓冲的安全随机生成。

## AES-GCM 加解密、Base64 包装与全局作用域隔离

<!-- axutils-example: features=[aes, base64] -->

```rust
use axutils::codec::base64::Base64Options;
use axutils::crypto::{AesCipher, AesMode, global_aes};

fn main() {
    let cipher = AesCipher::from_key_bytes([0x11; 32], AesMode::Gcm).unwrap();
    let ct_b64 = cipher
        .encrypt_base64("sensitive-payload", Base64Options::STANDARD)
        .unwrap();
    let plain = cipher
        .decrypt_base64(&ct_b64, Base64Options::STANDARD)
        .unwrap();
    assert_eq!(plain, b"sensitive-payload");

    // 推荐在测试中使用 GlobalCell::with_scoped 进行线程局部隔离。
    global_aes().with_scoped(cipher, || {
        let active = global_aes().get().unwrap();
        let hex = active.encrypt_hex("scoped").unwrap();
        assert_eq!(active.decrypt_hex(&hex).unwrap(), b"scoped");
    });
}
```

## MD5 遗留摘要与栈零化 CSPRNG

<!-- axutils-example: features=[md5, secure-random] -->

```rust
use axutils::crypto::{md5_hex, secure_random_bytes, secure_random_digits, secure_random_hex};

fn main() {
    assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");

    let token_bytes = secure_random_bytes(32).unwrap();
    assert_eq!(token_bytes.len(), 32);
    assert_eq!(secure_random_digits(6).unwrap().len(), 6);
    assert_eq!(secure_random_hex(16).unwrap().len(), 32);
}
```
