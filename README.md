# axutils

[![Rust 1.95+](https://img.shields.io/badge/rust-1.95%2B-orange.svg)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

`axutils` 4.0 是一个面向生产环境的模块化通用 Rust 工具库 Cargo Workspace：由 **17 个可独立按需引入的发布业务子包（L0–L3）** 与 **1 个零业务代码的 L4 根聚合门面 `axutils`** 构成。

- **默认零第三方依赖**：根门面 `axutils` 及核心 L0/L1/L2 子包均采用 `default = []`，按正交 feature 精确启用外部依赖；
- **清晰现代的 4.0 API**：彻底废除 `*Utils` 空壳与不可逆 `OnceLock`，提供强类型同步/异步正交客户端、`GlobalCell<T>`（支持热替换、卸载清零与作用域测试隔离）及统一的 `ErrorMeta` 脱敏错误契约；
- **全链路安全与性能护栏**：生产代码 `#![forbid(unsafe_code)]`，错误与观测全链路脱敏，敏感凭据自动 `Zeroize`，所有 I/O、嵌套解析与优雅停机均设显式预算上限。

> 从 `3.x` 升级？请阅读完整的 [3.x → 4.0 迁移指南](docs/MIGRATION-4.0.md)。

---

## 安装与引入方式

### 方式一：通过 L4 根聚合门面按需启用 Feature

```toml
[dependencies]
# 默认零第三方依赖：包含 core、codec(hex/utf8)、text(基础)、time(基础)、fs(同步)
axutils = "4.0"

# 按需启用正交能力（示例：AES-GCM + Base64 + 异步 HTTP JSON + Axum 服务）
# axutils = { version = "4.0", features = ["aes", "base64", "http-async", "http-json", "axum", "axum-tower-http"] }
```

### 方式二：直接引入单个 L0–L3 子包（最小编译图）

```toml
[dependencies]
axutils-crypto = { version = "4.0", features = ["aes", "secure-random"] }
axutils-http = { version = "4.0", features = ["async", "json"] }
```

---

## 快速上手

```rust
use axutils::{codec::hex, text::{format::escape_html, validate::is_email}};

let encoded = hex::encode_lower(b"axutils").unwrap();
assert_eq!(encoded, "61787574696c73");
assert_eq!(escape_html("<b>hi</b>"), "&lt;b&gt;hi&lt;/b&gt;");
assert!(is_email("dev@example.com"));
```

启用 `aes` 与 `base64` feature 后使用预展开轮密钥的 `AesCipher`：

```rust,ignore
use axutils::crypto::{AesCipher, AesMode, Base64Options};

let cipher = AesCipher::from_key_bytes([0x11; 32], AesMode::Gcm)?;
let token = cipher.encrypt_base64("hello", Base64Options::URL_SAFE_NO_PAD)?;
let plain = cipher.decrypt_base64(&token, Base64Options::URL_SAFE_NO_PAD)?;
assert_eq!(plain, b"hello");
```

---

## 17 个子包与 Feature 速览

| 层级 | 子包 | 根门面模块 | 根门面 Feature | 核心能力 |
| --- | --- | --- | --- | --- |
| **L0** | `axutils-core` | `axutils::core`（及 `cell`/`concurrency`/`error`/`path`/`secret`/`telemetry`/`tree`） | 默认可用；可选 `tracing` | `GlobalCell<T>`、`ErrorMeta`、`Secret`/`Redacted`、`maybe_start_timer!`、`build_forest`、`KeyedAdmission`、词法路径 |
| **L1** | `axutils-codec` | `axutils::codec` | 默认 `hex`/`Utf8`；可选 `codec-int`/`codec-float`/`codec-uuid`/`base64`/`charset`/`codec-serde` | 无密钥确定性编解码（`itoa`、`zmij`、`uuid`、Base64 四变体、6 种 WHATWG 字符集、十进制 `i64`/三态 Patch Serde 辅助） |
| **L1** | `axutils-text` | `axutils::text` | 默认可用；可选 `phone-validation`/`template-strfmt`/`template-minijinja`/`rand` | HTML 转义、占位符替换、UTF-8 掩码（含按部位邮箱掩码）、中文时长、零依赖邮箱/大陆手机/UUID/NUL 校验、双引擎模板与随机串 |
| **L1** | `axutils-time` | `axutils::time` | 默认可用；可选 `chrono`/`time`/`jiff` | `UnixTimestamp`、`TimeZoneOffset`、零依赖 `format_unix_{seconds,millis,micros}`/`is_valid_iso_date`、`const` `DateTimeTemplate` 与三大时间库统一格式化 |
| **L1** | `axutils-crypto` | `axutils::crypto` | `aes`/`md5`/`sha256`/`hmac`/`constant-time`/`secure-random`（与 `base64`/`tracing` 正交组合） | 6 变体预展开 `AesCipher`（3.x 密文 100% 兼容）、SHA-256/HMAC-SHA256/常时间比较、MD5 legacy 摘要、栈零化 CSPRNG、`global_aes()` |
| **L2** | `axutils-jwt` | `axutils::jwt` | `jwt` | 12 种 JWS 算法、`JwtCodec`（先验签后深度受限解码、`Clone`、可注入 `Clock`） |
| **L2** | `axutils-fs` | `axutils::fs` | 默认同步；可选 `fs-async`/`fs-temp` | 有界读写/原子写、防符号链接安全辅助、双缓冲流式 `transfer`、有界分批 `AsyncReadDir`（零 `tokio/fs`）与基于 `tempfile` 的同步/异步受控临时资源 |
| **L2** | `axutils-config` | `axutils::config` | `config` / `config-{yaml,toml,ini,async}` | JSON/`.env`/YAML/TOML/INI 加载、显式栈 `ConfigValue` 与防栈溢出 `DepthBudgetDeserializer` |
| **L2** | `axutils-log` | `axutils::log` | `log` | 控制台与滚动文件日志、`non_blocking` + `#[must_use] LogGuard`、局部 `build_dispatch` |
| **L2** | `axutils-rt` | `axutils::rt` | `rt` / `task-group` | 最小 Tokio 运行时构建、跨平台 `wait_for_shutdown`、`with_timeout`、`TaskGuard`、`TaskGroup` |
| **L3** | `axutils-scheduler` | `axutils::scheduler` | `scheduler` | Once / Interval / 6 段秒级 Cron（`jiff` + `croner`）、`shutdown_graceful` |
| **L3** | `axutils-http` | `axutils::http` | `http-sync` / `http-async` / `http-json` | 正交双端、链式 `RequestBuilder`、`Bytes` 零拷贝、16 分片单飞合并与 `RetryPolicy` 位图 |
| **L3** | `axutils-redis` | `axutils::redis` | `redis-{sync,async,cluster,cluster-async,invalidation}` | 正交双端（自研同步池，零 `r2d2`）、48 类统一 `CommandSpec`、有界 Lua `eval`/`eval_ro`（`RedisScriptReply`）、CSPRNG 租约锁与可观测失效队列（`RedisInvalidationEvent`） |
| **L3** | `axutils-sql` | `axutils::sql` | `sql-{postgres,mysql,sqlite,any}` / `sql` | 泛型 `SqlClient<DB>` + `AnySqlClient`、受管 `SqlTransaction<'c, DB>`、5 字节 `SqlState`、`SqlError::from_sqlx` 与唯一约束判定 |
| **L3** | `axutils-email` | `axutils::email` | `email-sync` / `email-async` | 正交双端、`Zeroizing` 凭据、异步 `Semaphore` 有界池与有界附件 |
| **L3** | `axutils-axum` | `axutils::axum` | `axum` / `axum-{tower,tower-http,governor,pagination}` | `AxumApp`、`AxumConfig` 真实限额挂载、`drain_timeout` 排空上限、CORS/RequestId/CatchPanic/逐路由超时/可组合 Governor/请求头/分页排序 |
| **L3** | `axutils-image` | `axutils::image` | `image` / `image-{jpeg,png,webp,gif,bmp,tiff,ico,async}` | 防炸弹多格式图片严格内容校验（流式预检 + 完整解码，默认零第三方图片依赖）与有界并发异步校验池 |

---

## 文档导航

- [3.x → 4.0 迁移指南](docs/MIGRATION-4.0.md)
- [架构基线](docs/architecture.md)
- [模块与子包映射](docs/module-map.md)
- [开发、测试与验收指南](docs/develop.md)
- [各领域使用示例](docs/examples/)
- [变更记录 (CHANGELOG)](CHANGELOG.md)
- [贡献指南](CONTRIBUTING.md) 与 [安全策略](SECURITY.md)

## 许可证

本项目采用 [MIT License](LICENSE) 开源许可。
