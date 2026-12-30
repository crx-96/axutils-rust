# `axutils` 4.0 架构基线

本文档定义 `axutils` 4.0 Cargo Workspace 的分层拓扑、固定边界、公共契约与安全红线。具体实现路径与导出速查见 [模块映射](module-map.md)，验证命令见 [开发与验收](develop.md)。

---

## 一、Workspace 分层拓扑（四层单向 DAG）

`axutils` 4.0 由 **17 个发布业务子包（L0–L3）**、**1 个 L4 根聚合门面 `axutils`** 及 **2 个内部非发布工程包（`axutils-testkit`、`xtask`）** 组成。内部依赖严格遵循单向 DAG（`L4 -> L3 -> L2 -> L1 -> L0`），严禁同层循环依赖或低层反向引用高层。

```mermaid
flowchart TD
    L4["L4 根聚合门面: axutils (零业务代码, 默认零第三方依赖)"]

    subgraph L3["L3 协议与业务基础设施"]
        sched["axutils-scheduler"]
        http["axutils-http"]
        redis["axutils-redis"]
        sql["axutils-sql"]
        email["axutils-email"]
        axum["axutils-axum"]
        img["axutils-image"]
    end

    subgraph L2["L2 运行时、配置、I/O 与鉴权"]
        jwt["axutils-jwt"]
        fs["axutils-fs"]
        cfg["axutils-config"]
        log["axutils-log"]
        rt["axutils-rt"]
    end

    subgraph L1["L1 纯计算、编解码与密码学"]
        codec["axutils-codec"]
        text["axutils-text"]
        time["axutils-time"]
        crypto["axutils-crypto"]
    end

    L0["L0 核心原语: axutils-core (默认零第三方依赖)"]

    L4 --> L3
    L4 --> L2
    L4 --> L1
    L4 --> L0

    sched --> rt
    axum --> rt
    img -. "async" .-> rt
    redis -. "invalidation" .-> rt
    sched & http & redis & sql & email & axum & img --> L0

    cfg --> fs
    jwt --> codec
    jwt & fs & cfg & log & rt --> L0

    text -. "template-strfmt" .-> codec
    crypto --> codec
    codec & text & time & crypto --> L0
```

内部工程包（`publish = false`）：
- `crates/axutils-testkit`：跨子包复用的高保真离线协议替身（`http`、`redis`、`smtp`、`sql`、`tls`），仅由各子包 `[dev-dependencies]` 引用。
- `crates/xtask`：工作区自动化门禁工具（`check-deps`、`check-docs`、`live-env`）。

---

## 二、固定边界

### 2.1 零第三方依赖基线
- **L0 `axutils-core`**、**L1 四子包（`codec`/`text`/`time`/`crypto`）**、**L2 `axutils-fs`**、**L3 `axutils-http`/`axutils-image`** 以及 **L4 根门面 `axutils`** 在 `--no-default-features` 下均保持**零外部第三方依赖**。
- 全部 17 个发布子包与根门面一律设置 `default = []`，可选重依赖必须挂载在正交 feature 下，且禁止隐式反向拉入无关依赖（如 `base64` 不拉 `aes`、`http-async` 不拉 `ureq`、`fs-async` 不启 `tokio/fs`、`image` 默认不拉任何图片解码器）。
- 依赖拓扑与已退役依赖禁令（`chrono-tz`、`ryu`、`regex`、`r2d2`、`futures-timer`、`async-tempfile`）由 `cargo xtask check-deps` 自动门禁强制校验。

### 2.2 公共入口与正交客户端
- **彻底废除 `*Utils` 空单元结构体**：领域能力直接以模块自由函数或强类型结构/客户端导出。
- **同步与异步正交拆分**：I/O 客户端分为独立同步类型（`HttpClient`、`RedisClient`、`EmailClient`）与异步类型（`AsyncHttpClient`、`AsyncRedisClient`、`AsyncEmailClient`），方法名不带 `_async` 后缀；SQL 层提供泛型强类型 `SqlClient<DB>` 与动态 `AnySqlClient`。
- **L4 根门面规范路径**：默认导出 `core`（及 `cell`/`concurrency`/`error`/`path`/`secret`/`telemetry`/`tree`）、`codec`、`text`、`time`、`fs`；按 feature 条件重导出 `crypto`、`jwt`、`config`、`log`、`rt`、`scheduler`、`http`、`redis`、`sql`、`email`、`axum`、`image`。

### 2.3 全局状态所有权：`GlobalCell<T>`
- 严禁在业务子包中使用不可逆的裸 `std::sync::OnceLock` 作为全局单例。
- 全部进程级全局入口统一基于 `axutils_core::cell::GlobalCell<T>`（纯标准库实现、零 Tokio 依赖），提供 `init`/`get`/`replace`/`take`、异步单飞 `get_or_try_init_async` 与线程/异步任务级作用域覆盖 `with_scoped`/`with_scoped_async`。
- 全局槽生命周期错误统一由 `axutils_core::cell::GlobalError { NotInitialized, AlreadyInitialized }` 承载，不污染任何业务领域错误枚举。

### 2.4 错误契约、全链路脱敏与内存安全
- **统一 `ErrorMeta`**：全部领域错误标注 `#[non_exhaustive]` 并实现 `axutils_core::error::ErrorMeta`（`category()`、`error_code()`、`is_retryable()`、`is_timeout()`）。
- **全链路脱敏**：`Display`、`Debug` 与 `std::error::Error::source()` 严禁暴露密钥、密码、令牌、连接 URL、业务值、文件路径敏感信息或第三方原始未脱敏错误对象。
- **敏感凭据擦除**：密钥、密码、临时随机缓冲与展开轮密钥统一使用 `axutils_core::secret::{Secret, SecretString, SecretBytes, Zeroize, Zeroizing}` 或底层 `zeroize` feature，析构或失败路径自动擦除。
- **零 `unsafe` 生产基线**：所有发布子包在 crate 根强制启用 `#![cfg_attr(not(test), forbid(unsafe_code))]`、`#![cfg_attr(docsrs, feature(doc_cfg))]` 与 `#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]`。

### 2.5 观测门控与零开销原则
- 取消 3.x 集中式 `src/telemetry/`，反转下沉为 `axutils_core::telemetry::{maybe_start_timer!, record_operation_event!}`。
- 未启用 `tracing` feature 时退化为零开销 no-op；启用 `tracing` 后经级别门控惰性读取时钟，且仅发射脱敏结构化字段（`operation`、`outcome`、`error_category`、`error_code`、`duration_ms`）。
- 根门面通过 `?/tracing` 弱依赖级联，确保开启 `tracing` 不会反向拉入任何未启用的业务子包。
