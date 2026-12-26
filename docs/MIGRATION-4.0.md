# `axutils` 3.x → 4.0 迁移指南

`axutils 4.0.0` 是一次彻底的架构与公共契约升级：从单一库重构为 **4 层 16 个可独立引入的发布子包 + L4 根聚合门面 `axutils`**，保留全部业务能力与跨生态互操作（**零功能删减**），同时彻底废除 `*Utils` 空单元结构体、裸 `OnceLock` 全局单例与 `_async` 冗余后缀，并落地 22 项安全、并发与性能整改。

---

## 一、快速选择引入方式

4.0 支持两种等价的消费模式：

- **整包门面引入**（推荐快速迁移）：继续依赖 `axutils = "4.0"`，按需开启正交 feature（默认 `--no-default-features` 零第三方依赖）。
- **单子包按需引入**（推荐最小编译依赖）：直接依赖所需 L0–L3 子包（如 `axutils-codec`、`axutils-crypto`、`axutils-http`、`axutils-axum`）。

---

## 二、17 个 `*Utils` 空壳废除对照表

4.0 彻底移除 `axutils::utils::*Utils` 空单元结构体，改为各领域模块直接导出自由函数或强类型客户端：

| 3.x 入口 (`axutils::utils::*`) | 4.0 门面路径 (`axutils::*`) | 独立子包路径 | 说明 |
| --- | --- | --- | --- |
| `TreeUtils` | `axutils::tree::build_forest` | `axutils_core::tree` | 连续数组索引 + 显式栈迭代 |
| `ConcurrencyUtils` | `axutils::concurrency::KeyedAdmission` | `axutils_core::concurrency` | 16 分片锁 + 拒绝零分配 |
| `PathUtils` | `axutils::path::*` | `axutils_core::path` | 词法路径自由函数 |
| `ConvertUtils` | `axutils::codec::{int,float,uuid}::*` | `axutils_codec::{int,float,uuid}` | `ryu` 合并至 `zmij`，`FloatBuffer: Default` |
| `CryptoUtils`（Hex/Base64/TextEncoding） | `axutils::codec::{hex,base64,TextEncoding}` | `axutils_codec` | 无密钥编解码迁入 `axutils-codec` |
| `CryptoUtils`（AES/MD5/CSPRNG） | `axutils::crypto::{AesCipher,md5,random}` | `axutils_crypto` | 6 变体预展开 `AesCipher` + `global_aes()` |
| `FormatUtils` / `RegUtils` / `RandomUtils` | `axutils::text::{format,mask,duration,validate,template,random}` | `axutils_text` | 零依赖 `is_email`/`is_phone_cn`；`render` 返回 `Result` |
| `TimeUtils` | `axutils::time::{UnixTimestamp,TimeZoneOffset,DateTimeTemplate,format_date,format_datetime}` | `axutils_time` | 删 5 个 deprecated panic 方法；`const` 模板 |
| `JwtUtils` | `axutils::jwt::{JwtCodec,global}` | `axutils_jwt` | 先验签后单遍深度受限解码；`Clone` + `Clock` |
| `FsUtils` / `FsUtilsContext` | `axutils::fs::*` | `axutils_fs` | 同步核心 + 单次 `spawn_blocking` 异步封装 |
| `ConfigUtils` | `axutils::config::{load,load_as,load_value,parse,parse_value}` | `axutils_config` | 显式栈值树 + `DepthBudgetDeserializer` |
| `LogUtils` | `axutils::log::{init_global,build_dispatch,LogGuard}` | `axutils_log` | `non_blocking` + `#[must_use] LogGuard` |
| `TokioUtils` | `axutils::rt::{build_runtime,run,spawn,wait_for_shutdown,TaskGroup,TaskGuard}` | `axutils_rt` | 跨平台统一无 Runtime 返回 `Err(RtError::RuntimeRequired)` |
| `SchedulerUtils` | `axutils::scheduler::{Scheduler,global}` | `axutils_scheduler` | 切 `jiff` + `croner(jiff)`；新增 `shutdown_graceful` |
| `HttpUtils` | `axutils::http::{HttpClient,AsyncHttpClient,global_sync,global_async}` | `axutils_http` | 正交双端 + 链式 `RequestBuilder` |
| `RedisUtils` | `axutils::redis::{RedisClient,AsyncRedisClient,global,global_async}` | `axutils_redis` | 自研同步池（零 `r2d2`）+ 统一 `CommandSpec` |
| `SqlxUtils` | `axutils::sql::{PgClient,MySqlClient,SqliteClient,AnySqlClient,global_*}` | `axutils_sql` | 泛型 `SqlClient<DB>` + 受管 `SqlTransaction<'c, DB>` |
| `EmailUtils` | `axutils::email::{EmailClient,AsyncEmailClient,global}` | `axutils_email` | 正交双端 + `Semaphore` 有界并发池 |
| `AxumUtils` | `axutils::axum::{AxumApp,AxumServer,global_server}` | `axutils_axum` | 真实挂载 `AxumConfig` 安全限额 + `drain_timeout` |

---

## 三、根门面 Feature 变更对照（3.x → 4.0）

4.0 根门面维持 `default = []`（零第三方依赖），并将耦合 feature 拆分为正交开关：

| 3.x Feature | 4.0 根门面 Feature | 变更说明 |
| --- | --- | --- |
| `itoa` | `codec-int` | 路由至 `axutils-codec/int` |
| `ryu` / `zmij` | `codec-float` | 合并移除 `ryu`，统一单引擎 `zmij` |
| `uuid` | `codec-uuid` | 路由至 `axutils-codec/uuid` |
| `encoding_rs` | `charset` | 路由至 `axutils-codec/charset` |
| `base64` | `base64` | 启用 `axutils-codec/base64` 与弱级联 `axutils-crypto?/base64`（不反向拉入 `aes`） |
| `regex` | *(已移除)* | `is_email`/`is_email_strict`/`is_phone_cn` 默认零依赖可用 |
| `logging` | `log` | 启用 `tracing` + `axutils-log` |
| `tokio` | `rt` | 路由至 `axutils-rt`（含 `signal`） |
| `fs-temp-async` | `fs-async` + `fs-temp` | 移除 `async-tempfile`，统一基于 `tempfile` |
| `http` / `http-async` | `http-sync` / `http-async` | 完全正交：`http-async` 不再拉入 `ureq`，`http-sync` 不拉入 `reqwest`/`tokio` |
| `email` / `email-async` | `email-sync` / `email-async` | 正交双端拆分 |
| `redis` / `redis-async` | `redis-sync` / `redis-async` | 正交双端拆分（移除 `r2d2`） |
| `sqlx-postgres` / `sqlx-mysql` / `sqlx-sqlite` / `sqlx` | `sql-postgres` / `sql-mysql` / `sql-sqlite` / `sql-any` / `sql` | 单驱动不再强绑 `sqlx/any`，动态模式由 `sql-any` 独立开启 |
| `md5` / `secure-random` / `aes` / `jwt` / `chrono` / `time` / `jiff` / `phone-validation` / `template-strfmt` / `template-minijinja` / `rand` / `fs-async` / `fs-temp` / `config*` / `task-group` / `scheduler` / `http-json` / `redis-cluster*` / `redis-invalidation` / `axum*` / `tracing` | 同名保留 | 统一转发至对应子包，`tracing` 通过 `?/tracing` 弱依赖级联 |

---

## 四、同步/异步正交拆分与去除 `_async` 后缀

3.x 中同一客户端混放同步与 `*_async` 方法，且异步特性常被迫携带同步依赖。4.0 统一改为独立正交客户端并去除方法名 `_async` 后缀：

- **HTTP**：`HttpClient`（同步）与 `AsyncHttpClient`（异步），均提供链式 `get/post/put/patch/delete/head/request` -> `RequestBuilder`，响应体统一为 `bytes::Bytes` 与 `resp.json::<T>()?`；删除原必败的 `head<T>()` 与 28 个镜像便捷方法。
- **Redis**：`RedisClient`（同步，自研锁外建连惰性驱逐池）与 `AsyncRedisClient`（异步），均通过统一 `CommandSpec` 暴露无 `_async` 后缀的 48 类命令与租约锁。
- **SQL**：强类型 `SqlClient<DB>`（别名 `PgClient`/`MySqlClient`/`SqliteClient`）与动态 `AnySqlClient`，统一提供 `execute`/`fetch_one`/`fetch_optional`/`fetch_all`/`fetch_scalar`/`begin`（无 `_async` 后缀）及继承 `max_rows` 的受管 `SqlTransaction<'c, DB>`。
- **Email**：`EmailClient`（同步）与 `AsyncEmailClient`（异步，内置 `Semaphore(max_connections)` 有界并发连接池），统一调用 `send(&self, EmailMessage)`。

---

## 五、全局单例迁移：`OnceLock` → `GlobalCell<T>`

4.0 彻底废除 9 处不可逆 `OnceLock`，统一通过 `axutils_core::cell::GlobalCell<T>` 暴露全局槽：

- `global_aes()`、`axutils_jwt::global()`、`axutils_scheduler::global()`、`axutils_http::{global_sync, global_async}()`、`axutils_redis::{global, global_async}()`、`axutils_sql::{global_postgres, global_mysql, global_sqlite, global_any}()`、`axutils_email::global::{global_sync, global_async}()`、`axutils_axum::global_server()`。
- **新能力**：
  - `init(value)`：一次性初始化，重复返回 `Err(GlobalError::AlreadyInitialized)`；
  - `get()`：读取共享 `Arc<T>`，未初始化返回 `Err(GlobalError::NotInitialized)`；
  - `replace(value)` / `take()`：支持热替换与显式卸载清零；
  - `get_or_try_init_async(f)`：纯标准库（零 Tokio 依赖）异步单飞初始化；
  - `with_scoped(temp, f)` / `with_scoped_async(temp, fut)`：线程/异步任务级临时覆盖，测试无需起独立进程即可 100% 隔离。

---

## 六、错误契约迁移：`ErrorMeta` 与 `GlobalError`

1. **移除业务枚举中的生命周期变体**：所有领域错误枚举不再包含 `NotInitialized` / `AlreadyInitialized`，请改为匹配 `axutils_core::cell::GlobalError`。
2. **统一 `ErrorMeta`**：全部领域错误标注 `#[non_exhaustive]` 并实现 `ErrorMeta`（`category()`、`error_code()`、`is_retryable()`、`is_timeout()`）。
3. **全链路脱敏**：`Display`、`Debug` 与 `Error::source()` 均不再泄露凭据、URL、业务值或第三方未脱敏底层错误对象（例如 `AxumError`、`RtError` 的 `Io`/`Signal` 仅保留标准 `io::ErrorKind`，`source()` 恒返回 `None`）。

---

## 七、淘汰的 6 项内部冗余依赖

| 已移除依赖 | 4.0 替代方案 |
| --- | --- |
| `chrono-tz` | `axutils-scheduler` 迁至 `jiff`（`std` + `tzdb-bundle-always`）+ `croner`（`jiff`），一并消除 `RUSTSEC-2026-0555` |
| `ryu` | `axutils-codec/float` 统一使用单引擎 `zmij`（删除 `FloatFormat`） |
| `regex` | `axutils-text` 零依赖字节/字符扫描实现 `is_email`/`is_email_strict`/`is_phone_cn` |
| `r2d2` | `axutils-redis` 自研锁外建连 + checkout 惰性驱逐同步池 |
| `futures-timer` | `axutils-rt` 与 `axutils-axum` 统一改用 `tokio::time` |
| `async-tempfile` | `axutils-fs` 同步/异步临时资源统一基于 `tempfile` 并提供可失败 `close()`/`close_async()` |

---

## 八、重点行为与安全变更速览

- **密码学 (`axutils-crypto`)**：`AesCipher` 构造期预展开 6 变体轮密钥并析构清零，**100% 兼容 3.x 二进制密文容器格式**（`nonce||ct||tag` / `iv||ct`）；CSPRNG 改为 `Zeroizing<[u8; 64]>` 栈缓冲直写。
- **JWT (`axutils-jwt`)**：`JwtCodec::decode` 改为先验签再单遍带深度预算 JSON 解码；实现 `Clone` 并公开 `Clock` / `decode_at`。
- **时间 (`axutils-time`)**：引入具名 `UnixTimestamp`（移除 5 个 deprecated panic 方法）与编译期 `const` `DateTimeTemplate`；`format_date` / `format_datetime` 通过 Sealed Trait 统一对接 `chrono`/`time`/`jiff`。
- **配置 (`axutils-config`)**：JSON/TOML 值树改显式栈迭代构建；强类型反序列化包裹 `DepthBudgetDeserializer` 防超深嵌套栈溢出；`strip_prefix('\u{feff}')` 零搬移去 BOM。
- **文件系统 (`axutils-fs`)**：流式传输移除循环内逐块 `flush`，双缓冲 `(&[u8], &mut Vec<u8>)` 零重分配；`FsTempConfig` 与 `FsTransferOptions` 私有化字段前置校验。
- **SQL (`axutils-sql`)**：新增 5 字节栈值 `SqlState([u8; 5])`，提供 `is_postgres_transaction_conflict()` 与 `is_unique_violation()`。
- **Axum (`axutils-axum`)**：`AxumConfig` 限额（`max_body_bytes`/`service_timeout`/`max_concurrency`）在 `build()` 真实挂载生效，未启用对应 feature 时编译期隐藏 setter；新增 `drain_timeout` 防止慢连接卡死停机；`AxumApp::with_state`/`into_server_builder` 直接返回 `Result`；`AxumCorsConfig` 全字段私有化。
- **调度器 (`axutils-scheduler`)**：`SchedulerConfig` 字段私有化；缓存已探测 `tokio::runtime::Id`；`cancel` 返回 `bool`，`shutdown` 返回 `()` 并新增 `shutdown_graceful(timeout)`。
- **日志 (`axutils-log`)**：文件写入迁至 `tracing_appender::non_blocking` 并返回 `#[must_use] LogGuard`；新增 `build_dispatch` 支持局部测试作用域。
