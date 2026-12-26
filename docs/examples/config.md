# 多格式有界配置加载示例（`axutils::config`）

`axutils::config` 默认支持 JSON 与 `.env`（dotenv），可通过 `config-yaml`、`config-toml`、
`config-ini` 按需启用额外格式，并通过 `config-async` 复用 `axutils::fs` 异步读取。

JSON 与 TOML 值树采用显式栈迭代构建与显式栈析构，有类型反序列化经由嵌套深度预算拦截
恶意深层输入。

## 解析内存 JSON 与有类型反序列化

<!-- axutils-example: features=[config] deps=[serde:derive] -->

```rust
use axutils::config::{self, ConfigFormat, ConfigLoader};
use serde::Deserialize;

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct AppConfig {
    host: String,
    port: u16,
}

fn main() {
    let raw = "\u{feff}{\"host\":\"127.0.0.1\",\"port\":8080}";
    let parsed: AppConfig = config::parse(raw, ConfigFormat::Json).unwrap();
    assert_eq!(parsed.host, "127.0.0.1");
    assert_eq!(parsed.port, 8080);

    let loader = ConfigLoader::new()
        .with_max_bytes(64 * 1024)
        .unwrap()
        .with_max_depth(16)
        .unwrap();
    let value = loader.parse_value("{\"env\":\"prod\"}", ConfigFormat::Json).unwrap();
    assert!(value.as_table().is_some());
}
```

## 解析 `.env` 文本

<!-- axutils-example: features=[config] -->

```rust
use axutils::config::{self, ConfigFormat};

fn main() {
    let dotenv = "APP_NAME=axutils\nAPP_PORT=9000\n";
    let value = config::parse_value(dotenv, ConfigFormat::Env).unwrap();
    let map = value.as_table().unwrap();
    assert_eq!(map.get("APP_NAME").and_then(|v| v.as_str()), Some("axutils"));
}
```
