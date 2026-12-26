# 确定性编解码与数值转换示例（`axutils::codec`）

4.0 将无密钥编解码、字符集与数值/UUID 栈缓冲转换统一收口至 `axutils::codec`：

- 默认零第三方依赖：十六进制 `hex` 与 `TextEncoding::Utf8`；
- `codec-int`：12 种内建整数基于 `itoa` 的无堆分配栈缓冲格式化；
- `codec-float`：`f32` / `f64` 单引擎 `zmij` 格式化（已移除 `ryu` 与 `FloatFormat`）；
- `codec-uuid`：UUID 标准小写连字符格式的栈缓冲编码与解析；
- `base64`：RFC 4648 四变体严格 Base64 编解码（含 `encode_text` / `decode_text`）；
- `charset`：6 种 WHATWG 传统字符集（GBK、GB18030、Big5、Shift_JIS、EUC-KR、windows-1252）。

## 默认零依赖 Hex 与 UTF-8

<!-- axutils-example: features=[] -->

```rust
use axutils::codec::{TextEncoding, hex};

fn main() {
    let encoded = hex::encode_lower([0xde, 0xad, 0xbe, 0xef]).unwrap();
    assert_eq!(encoded, "deadbeef");
    assert_eq!(hex::decode(&encoded).unwrap(), vec![0xde, 0xad, 0xbe, 0xef]);

    let bytes = TextEncoding::Utf8.encode("你好").unwrap();
    assert_eq!(TextEncoding::Utf8.decode(&bytes).unwrap(), "你好");
}
```

## 整数、单引擎浮点、UUID 与 Base64

<!-- axutils-example: features=[codec-int, codec-float, codec-uuid, base64, charset] -->

```rust
use axutils::codec::{
    TextEncoding,
    base64::{self, Base64Options},
    float::{self, FloatBuffer},
    int::{self, IntegerBuffer},
    uuid::{self, UuidBuffer},
};

fn main() {
    let mut ibuf = IntegerBuffer::new();
    assert_eq!(int::integer_to_str(-42_i32, &mut ibuf), "-42");
    assert_eq!(int::string_to_integer::<u16>("65535").unwrap(), 65535);

    let mut fbuf = FloatBuffer::default();
    assert_eq!(float::float_to_str(1.5_f64, &mut fbuf), "1.5");
    assert_eq!(float::float_to_string(-0.25_f32), "-0.25");

    let parsed = uuid::string_to_uuid("550E8400-E29B-41D4-A716-446655440000").unwrap();
    let mut ubuf = UuidBuffer::default();
    assert_eq!(
        uuid::uuid_to_str(&parsed, &mut ubuf),
        "550e8400-e29b-41d4-a716-446655440000"
    );

    let b64 = base64::encode_text("中文", TextEncoding::Gbk, Base64Options::URL_SAFE_NO_PAD).unwrap();
    let back = base64::decode_text(&b64, TextEncoding::Gbk, Base64Options::URL_SAFE_NO_PAD).unwrap();
    assert_eq!(back, "中文");
}
```
