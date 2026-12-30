# Changelog

本文件记录 `axutils` 各版本的公共 API、运行时行为、错误与安全边界，以及面向使用者的兼容性变化。
重大重构同时提供简短的结构与维护摘要；检查结果由实际验收交付说明，不将未执行的测试记为通过。
未发布的变更记入 `[Unreleased]`，发布时按 `Cargo.toml` 的 `[package].version` 归档。

## [4.1.0]

### Added

- **`axutils-image` RAII 所有权托管异步校验池与格式辅助（含上游问题 RS-1 修复）**：
  - `ImageValidationPool::validate_with_owner`（`async` feature）：支持将调用方临时文件 RAII 句柄一并移入 `spawn_blocking`，无需额外 `try_clone` 文件句柄，且在外层 Future 取消时保证阻塞解码完成后先释放 `owner` 再归还并发许可，正常/校验失败路径返回 `Result<(ValidatedImageInfo, O), (ImageValidationError, Option<O>)>` 完整归还所有权；
  - 新增内存字节校验 `validate_image_bytes`、`ImageValidationPool::validate_bytes`、零解码魔数格式嗅探 `detect_image_format` / `detect_image_format_bytes`，以及 `ImageFormat::{extension, from_extension, enabled_formats}`。
- **L0–L1 基础子包零新增依赖高频能力增强**：
  - `axutils-core`：新增 `GlobalCell::get_or_try_init`（基于 `Condvar` 协调同步/异步单飞）、`TreeNode::{into_preorder, try_visit_preorder}`（显式栈防爆栈遍历）与 `path::join_within`（词法防路径穿越拼接）；
  - `axutils-codec`：新增 `hex::decode_fixed`（栈数组零堆分配）与 `CodecError::InvalidHexLength`、`base64::{encode_into, decode_into}`（复用缓冲且失败自动回滚）、`serde::decimal_i64::{serialize, serialize_option, serialize_vec}`；
  - `axutils-text`：新增 `format::truncate_chars`（未超限零拷贝 Unicode 安全截断）、`mask::mask_keep_ends`（通用防重叠首尾保留脱敏）与 `validate::is_id_card_cn`（零依赖 18 位身份证日期与 ISO 7064 MOD 11-2 校验位校验）；
  - `axutils-time`：新增零依赖 RFC 3339 严格解析 `parse_rfc3339_unix_seconds` / `parse_rfc3339_unix_millis` 与 `TimeError::InvalidRfc3339`、`TimeZoneOffset::from_hm`（支持非整点时区偏移并防符号冲突）、`UnixTimestamp::{checked_sub_seconds, elapsed_since}`；
  - `axutils-crypto`：新增 AEAD 附加认证数据 `AesCipher::{encrypt_with_aad, decrypt_with_aad}` 与 `CryptoError::UnsupportedAad`（CBC 显式拒绝）、`hmac::{hmac_sha256_hex, verify_hmac_sha256_hex}`、以及 `random::{secure_random_bytes_into, secure_random_secret_bytes, secure_random_alphanumeric}`。
- **L2 运行与配置子包高频能力增强**：
  - `axutils-jwt`：新增零载荷分配纯验签 `JwtCodec::{verify, verify_at}`、按次自定义验证规则 `JwtCodec::{decode_with_validation, decode_at_with_validation}` 与能力查询 `can_sign` / `can_verify`；
  - `axutils-fs`：新增有界偏移切片读取 `read_bytes_range{,_async}`、同目录流式原子复制 `copy_file_atomic{,_async}`、以及显式栈不跟随软链目录的有界目录树遍历 `FsWalkOptions` / `walk_dir{,_async}`；
  - `axutils-config`：新增显式栈深度受限合并 `ConfigValue::merge`、`ConfigLoader::{deserialize_value, deserialize_path}` 与可选文件加载 `load_optional{,_async}` / `load_value_optional{,_async}`；
  - `axutils-log`：新增控制台输出流选择 `LogStream::{Stdout, Stderr}`、`LogConfig::{with_stream, with_ansi, with_thread_ids, with_file_line, with_env_directives, run_scoped}` 及只读访问器；
  - `axutils-rt`：补齐 `TaskGuard::{join, cancel_and_wait, into_inner}` 生命周期闭环，新增顶层 `join`、`bounded_broadcast` 及 `TaskGroup::{drain, spawn_on}`。
- **L3 领域子包高频能力增强与文档补充（含上游问题 RS-2）**：
  - `axutils-scheduler`：新增 `Scheduler::{active_task_count, is_shutdown, is_active, register_interval_with_initial_delay}` 与无需 runtime 的 `TaskSchedule::{validate, next_delay_from}`；
  - `axutils-http`：新增 `HttpError::HttpStatus`、`HttpResponse::{is_redirection, is_client_error, is_server_error, header_str, error_for_status}`、`bearer_auth` / `with_bearer_auth` 认证头校验设置，以及 `SyncRequestBuilder::send_json` / `AsyncRequestBuilder::send_json`；
  - `axutils-redis`：在 `eval` / `eval_ro` 同步与异步双端 rustdoc 显式写明四项输入/响应预算叠加口径（RS-2，保持现有安全预算不放宽）；新增 `RedisClient` / `AsyncRedisClient` 的 `hmget` / `hmget_bytes` 与 `RedisTransaction::{incr_by, decr_by, pexpire}`；
  - `axutils-sql`：对称新增 `SqlClient` / `SqlTransaction` 的 `fetch_scalar_optional` / `fetch_all_scalar`，以及 `SqlClient::{ping, pool_size, num_idle, with_transaction}`；
  - `axutils-email`：新增 `EmailMessageBuilder::{cc_many, bcc_many, reply_to}` 与双栈 SMTP 探活 `EmailClient::verify_connection` / `AsyncEmailClient::verify_connection`；
  - `axutils-axum`：新增 `Pagination::limit_and_offset`、`Page::{total_pages, has_next, map}`、`AxumServerBuilder::into_router`、`AxumServer::router` 与 `middleware::request_id`（`tower-http`）。

## [4.0.3]

### Added

- **新建 L3 防炸弹图片内容校验子包 `axutils-image`**：默认零第三方图片依赖（`default = []`），提供正交格式特性（`jpeg`/`png`/`webp`/`gif`/`bmp`/`tiff`/`ico`）与有界并发异步校验池（`async` -> `ImageValidationPool`）；基于 `BufReader + Seek` 流式预检与 `try_reserve_exact` 可失败分配，覆盖严格尾标记预检、PNG/APNG 双路径解码、JPEG 严格模式与扫描上限、WebP RIFF/ANMF/ALPH 校验、经典 TIFF IFD 成环/标签展开/分块与内嵌 JPEG 防重叠放大及累计预算校验、ICO 防重叠放大与子图一致性校验，并通过全链路脱敏的 `ImageValidationError`（含 `ErrorMeta` 与 `is_client_error()`）区分客户端输入错误与服务端资源/配置错误。
- **`axutils-redis` 有界 Lua 脚本与失效队列可观测性**：新增 `eval` / `eval_ro` 与有界响应模型 `RedisScriptReply`、`RedisError::InvalidScript`，单机与 Cluster 双后端均为非幂等写脚本 `eval` 隔离独立零重发连接/连接池（`retries = 0`）；失效队列新增 `RedisInvalidationEvent` 7 类事件、`with_client_resolver` 惰性客户端解析与 `with_observer` 锁外回调观测，并在空 `enqueue` 时唤醒滞留项。
- **`axutils-crypto` SHA-256、HMAC-SHA256 与常时间比较**：新增正交 feature `sha256`、`hmac`（启用 `hmac/zeroize` 与 `sha2/zeroize` 自动清零派生状态）与 `constant-time`，导出 `sha256::{sha256_bytes, sha256_hex, Sha256Hasher}`、`hmac::{HmacSha256Key, HmacSha256, hmac_sha256, verify_hmac_sha256}`、`constant_time_eq` 与 `CryptoError::EmptyHmacKey`。
- **`axutils-sql` 原生 `sqlx::Error` 脱敏适配**：新增 `SqlError::from_sqlx`、`From<&sqlx::Error>`、`SqlState::from_sqlx`、`is_unique_violation`（不误判通用 `23000`）及 `SqlTransportErrorKind::{Column, WorkerCrashed}`（并将 `WorkerCrashed` 纳入 `is_infrastructure_unavailable()`）。
- **`axutils-time` 零依赖公历换算与时间戳算术**：新增默认零依赖 `format_unix_seconds` / `format_unix_millis` / `format_unix_micros`、`is_valid_iso_date`（`i128` 欧几里得除法防溢出）以及 `UnixTimestamp::{checked_add_seconds, milliseconds_u64}`、`TimeError::TimestampOutOfRange`。
- **`axutils-axum` 请求头、可组合中间件与分页排序模块**：
  - 公开 `headers` 模块：`BearerError`、`extract_bearer_token`（严格 RFC 6750 脱敏）、`negotiate_language`、`append_vary`；
  - 公开 `middleware` 模块（保留顶层兼容导出）：逐路由 `RouteTimeoutLayer` 与换体保头辅助、`ConcurrencyLimitLayer` + `AxumServerBuilder::without_default_concurrency_limit`、`IpSource` / `ConfiguredIpKeyExtractor` / 可组合 `governor_layer` 与请求驱动 `GovernorCleanupLayer` / `GovernorCleanupHandle`（支持 `AxumServerBuilder::with_governor_cleanup_handle` 随停机停止）；
  - 新增可选 `pagination` feature（仅依赖可选 `serde`）：`SortDirection`、`SortOrder`、`SortParseError`、`parse_sort`、`deserialize_sort`、`deserialize_positive_or_default_i64`、`Pagination::checked_offset`、`Page`。
- **`axutils-codec`、`axutils-fs`、`axutils-text` 通用辅助扩展**：
  - `axutils-codec` 新增可选 `serde` feature，导出 `serde::decimal_i64::*` 与 `serde::patch::deserialize_present`；
  - `axutils-fs` 新增无符号链接路径/裁剪/fsync 辅助（`require_regular_file_no_symlink`、`require_dir_no_symlink`、`ensure_dir_chain_no_symlink`、`prune_empty_ancestors`、`sync_file_and_ancestors`），并在保持零 `tokio/fs` 契约的前提下提供基于 `std::fs::ReadDir` + `spawn_blocking` 的有界分批 `AsyncReadDir` / `read_dir_async`；
  - `axutils-text` 新增默认零依赖 `validate::{is_uuid_hyphenated, has_nul, is_nonblank_no_nul}` 与 Unicode 安全 `mask::mask_email_with_parts`。
- **L4 根门面与工作区门禁同步**：根 `axutils` 新增 `image` 重导出及 14 个正交 feature（`codec-serde`、`sha256`、`hmac`、`constant-time`、`axum-pagination`、`image`、`image-{jpeg,png,webp,gif,bmp,tiff,ico,async}`）；`cargo xtask check-deps` 扩展至 20 成员与 62 条正交 feature 依赖隔离规则。

### Changed

- **`axutils-axum` 精简 `tower` 特性依赖**：`axutils-axum/tower` 改由自研 `ConcurrencyLimitLayer` 承接，移除不再使用的 `tower/util`、`tower/limit`、`tower/load-shed` 依赖特性传递。

## [4.0.2]

### Added

- **`axutils-axum` 请求级 `tracing::Span` 自动透传 `request_id`**：在启用 `tracing` feature 后，`AxumServerBuilder::with_request_id`（及自动开启该层的 `with_http_trace`）会在最外层以 `target = "axutils::axum"`、`ERROR` 级别的 `http_request` Span 包裹整条请求链路，仅记录脱敏 `request_id` 字段，使 `catch_panic`、内层中间件、handler 与 `sqlx::query` 等下游日志在各日志级别（含 `EnvFilter = "error"` / `error,sqlx::query=debug`）下均自动携带同一 `request_id`，且在默认 `FmtSpan::NONE` 下不额外产生空日志；关闭 `tracing` feature 时保持零额外开销。

### Changed

- **`axutils-axum` 完成日志去重与内部模块拆分**：`http request completed` 事件不再重复输出 `request_id` 字段（改由同 target 外层 `http_request` Span 统一透传）；将 `AxumCorsConfig` / `CorsOrigin` 与 `with_cors` 拆分至独立内部子模块 `cors_support`，对外导出与行为保持 100% 兼容。

## [4.0.1]

### Added

- **`axutils-sql` 可配置 SQLx 原生语句与慢查询日志**：新增 `SqlStatementLogLevel`（`Off`/`Error`/`Warn`/`Info`/`Debug`/`Trace`，默认 `Off`，实现 `fmt::Display`）以及 `SqlConfig::with_statement_log_level`、`SqlConfig::with_slow_statement_logging` 与对应只读访问器；四个驱动后端（`postgres`/`mysql`/`sqlite`/`any`）不再硬编码禁用语句日志，默认保持关闭以守住脱敏基线，显式开启后由 SQLx 直接发射 `target = "sqlx::query"` 原生 `tracing` 事件（无需 `tracing-log` 桥接）。

## [4.0.0]

> 重大架构与公共契约升级，所有对外业务能力 100% 零删减。完整对照与升级步骤见 [docs/MIGRATION-4.0.md](docs/MIGRATION-4.0.md)。

### Architecture & Breaking Changes

- **Cargo Workspace 多子包重构**：拆分为 4 层单向 DAG（`L4 -> L3 -> L2 -> L1 -> L0`），包含 **16 个可独立引入的发布业务子包**（`axutils-core`、`axutils-codec`、`axutils-text`、`axutils-time`、`axutils-crypto`、`axutils-jwt`、`axutils-fs`、`axutils-config`、`axutils-log`、`axutils-rt`、`axutils-scheduler`、`axutils-http`、`axutils-redis`、`axutils-sql`、`axutils-email`、`axutils-axum`）、**L4 纯聚合根门面 `axutils`** 及 **2 个内部非发布包**（`axutils-testkit`、`xtask`）；根门面与 L0/L1/`fs` 默认零第三方依赖。
- **彻底废除 17 个 `*Utils` 空单元结构体与 9 处不可逆 `OnceLock`**：各领域直接导出自由函数与强类型客户端；全部全局单例统一迁至纯标准库零 Tokio 的 `axutils_core::cell::GlobalCell<T>`（支持 `init`/`get`/`replace`/`take`/`get_or_try_init_async`/`with_scoped`/`with_scoped_async`）。
- **同步与异步正交拆分并去除 `_async` 后缀**：拆分 `HttpClient`/`AsyncHttpClient`、`RedisClient`/`AsyncRedisClient`、`EmailClient`/`AsyncEmailClient` 及泛型强类型 `SqlClient<DB>`（`PgClient`/`MySqlClient`/`SqliteClient`）+ `AnySqlClient`，并正交化对应 feature 开关。
- **统一 `ErrorMeta` 与全链路脱敏**：所有领域错误枚举标注 `#[non_exhaustive]` 并实现 `axutils_core::error::ErrorMeta`，移除各业务枚举中的 `NotInitialized`/`AlreadyInitialized`（由 `GlobalError` 承载）；全链路 `Display`/`Debug`/`Error::source()` 脱敏（彻底修复 `AxumError`/`RtError` 的 `source()` 泄露底层 `&io::Error` 破口）。
- **淘汰 6 项内部冗余依赖**：移除 `chrono-tz`（`axutils-scheduler` 切 `jiff` + `croner(jiff)` 并消除 `RUSTSEC-2026-0555`）、`ryu`（合并至单引擎 `zmij`）、`regex`（零依赖校验）、`r2d2`（自研锁外建连惰性驱逐同步池）、`futures-timer`（改用 `tokio::time`）、`async-tempfile`（统一基于 `tempfile`）。

### Security, Reliability & Performance

- **Core & Codec & Text & Time**：16 分片无伪共享 `KeyedAdmission`（拒绝零分配）；连续索引迭代 `tree::build_forest`；`escape_html` 字节整段切片快路径；零依赖 `is_email`/`is_email_strict`/`is_phone_cn` 与 32B 栈缓冲 `is_phone`；`strfmt` `FlatMapSerializer` 混合快路径与 `Result<String, TemplateError>`；`UnixTimestamp` 具名结构（移除 5 个 deprecated panic 方法）与编译期 `const` `DateTimeTemplate` + 三大时间库统一 Sealed Trait。
- **Crypto & JWT**：`AesCipher` 构造期预展开 6 变体轮密钥并析构清零（100% 兼容 3.x 二进制密文容器格式）；CSPRNG 改用 `Zeroizing<[u8; 64]>` 栈缓冲直写；`JwtCodec::decode` 改为先验签后单遍深度受限解码，支持 `Clone` 与可注入 `Clock`。
- **FS & Config & Log & Rt**：`axutils-fs` 移除异步流式循环内逐块 `flush`，双缓冲零重分配 `transfer` 与单次 `spawn_blocking` 异步封装；`axutils-config` 显式栈值树、`DepthBudgetDeserializer` 强类型防栈溢出与 `strip_prefix('\u{feff}')` 零搬移去 BOM；`axutils-log` 接入 `tracing_appender::non_blocking` + `#[must_use] LogGuard` 与 `build_dispatch`；`axutils-rt` 跨平台统一无 runtime 返回 `Err(RtError::RuntimeRequired)`。
- **Scheduler & HTTP & Redis & SQL & Email & Axum**：`Scheduler` 缓存 `runtime::Id` 并新增 `shutdown_graceful`；`HttpClient`/`AsyncHttpClient` 改链式 `RequestBuilder`、`Bytes` 零拷贝、16 分片单飞合并与 64B `Copy` `RetryPolicy` 位图；`Redis` 统一 48 类 `CommandSpec`、锁外异步 Cluster 单飞握手、有界事务池与 `BinaryHeap` 失效队列；`SqlClient` 新增 5 字节 `SqlState([u8; 5])` 与受管 `SqlTransaction`；`AsyncEmailClient` 引入 `Semaphore(max_connections)` 有界并发池与 `Zeroizing<String>` 凭据；`AxumServer` 真实挂载 `AxumConfig` 安全限额（编译期隐藏未启用 feature 的 setter）、新增 `drain_timeout` 排空上限、路由收敛立即返回 `Result`、`AxumCorsConfig` 全字段私有化及 Governor 低频条件收缩；全仓统一 `maybe_start_timer!` 惰性观测门控。

### Testing, Tooling & Documentation

- 建立 `axutils-testkit` 高保真离线协议替身（`HttpMockServer`、`RespClusterMock`、`SmtpMockServer`、`SqlWireStub`）与 `xtask`（`check-deps`、`check-docs`、`live-env`）。
- 落地宿主机防卡顿三件套（`.cargo/config.toml`、`debug = "line-tables-only"`、`.config/nextest.toml` 四分组限流），收敛各子包为单 `tests/it.rs`，全部 16 个发布子包实测覆盖率超越 L0/L1 ≥ 90% 与 L2/L3 ≥ 82% 水线。
- 全面重写 `AGENTS.md`、`docs/rules/personal.md`、项目审查 Skill、`README.md`、`CONTRIBUTING.md`、`SECURITY.md`、`docs/architecture.md`、`docs/module-map.md`、`docs/develop.md` 并新增 `docs/MIGRATION-4.0.md`。

## [3.3.0]

### Fixed

- 修复 HTTP 合并请求在启用 `tracing` 且选为 leader 时，若自定义 `Subscriber` 在 `leader` 观测事件回调中 panic，因 `SyncLeaderGuard`/`AsyncLeaderGuard` 尚未建立而导致在途键与容量槽位永久遗留的异常窗口；守卫现提前至 `Leader` 分支首句建立且不吞没 panic。
- 加固 `Axum` 生命周期关闭状态机全部 8 处状态锁访问（含 `StartGuard::drop` 与 `ActiveGuard::drop`），改用 `PoisonError::into_inner` 安全恢复，防止锁毒化后在 `Drop` 或状态查询/迁移路径触发二次 panic。

### Changed

- 将 `TokioError::Display` 文案由中文统一为脱敏英文，与其余公开错误类型保持一致；枚举变体、`Error::source()` 与错误分类不变。
- 将生产无用的 `serde/derive` 从 `[dependencies]` 迁至 `[dev-dependencies]`，并移除 `serde_json/unbounded_depth`（保留 `jwt` 所需的 `serde_json?/raw_value`）；若下游依赖 `axutils` 间接启用 `serde/derive` 或超深 JSON 解析，请在下游 `Cargo.toml` 中显式声明对应 feature。

### Refactored

- 删除 14 个 3–5 行私有 `src/utils/*_utils.rs` 转发空壳，由 `src/utils/mod.rs` 直接 `pub use` 各领域 `*Utils`（公共路径与 feature gate 100% 不变），仅保留 4 个独立无状态实现模块（`format_utils`/`path_utils`/`random_utils`/`reg_utils`）。
- 统一内部目录与职责边界：拆分 `src/logging/{config,error}.rs`、`src/http/coalesce/cache.rs`，将 `crypto/aes` 与 `redis/client/{sync,asynchronous}` 统一为 `name.rs + name/` 风格；修正 `redis::invalidation` 通过 `crate::tokio` 受控内部接口调用运行时能力；收拢 `telemetry` 重复 `#[cfg]` 与初始化事件宏、`sqlx` 8 处查询样板、`redis` 同步/异步命令装配及 `axum` Governor 配置与单一清理定时器。
- 补齐全部 22 个缺失 `Debug` 的公开类型（敏感/客户端/泛型/缓冲类型采用脱敏手写 `Debug` 且不加多余泛型 bounds），在 `src/lib.rs` 启用 `#![cfg_attr(not(test), forbid(unsafe_code))]`、`#![cfg_attr(docsrs, feature(doc_cfg))]` 与 `#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]`，并在 `docs.rs` 元数据与 CI 启用 `-W missing_docs`。

### Performance

- 实测驱动的热路径优化（无收益或噪声内实验均已回退）：
  - **HTTP**：`CompletedCache` 引入 `generation: u64` 懒删除与队列硬上限/溢出压缩、`finish` 移出外锁 `publish`、`Arc<HttpHeaders>` 与 `RequestKey` 预存哈希、`AsyncFlight::wait` 改栈上 `pin!`、Header 单遍构造与有界 `Content-Length` 预分配（`set_overwrite_8` -14.0%、`completed_cache_hit` -16.25%）。
  - **Redis**：异步单机与 Cluster 连接增加仅缓存成功态的 `OnceLock` 无锁快路径（保留失败共享、重试、取消与事务独立锁），`invalidation/pending` 按有界条数精确预分配批次容器。
  - **Crypto & JWT**：Base64 静态 `const` 引擎、Hex 单遍 256B LUT 解码、JWT 12 算法预编码头与直接 `sign`/`verify`（`hex/decode_1k` -68.8%、`jwt/hs256/encode` -21.8%、`decode` -15.3%）。
  - **核心纯计算域**：`replace_placeholders` 首字节过滤表（-77.2%）、`mask` ASCII 快路径（-54.3%）、`is_phone_cn`（-88.6%）与 `is_email_strict` 纯字节校验、`PathUtils::join` 单遍组件栈（-33.9%）、`time::template` 常用格式字节快路径（-89.7%）、`convert::integer_to_string` 精确分配（-12.8%）、`config::env` `BTreeMap::entry`（-28.8%）。
  - **I/O 与 Runtime**：`fs` 读文件 1 MiB 有界预分配与流式传输 buffer 复用（`read_bytes_64k` -28.9%、`copy_file_with_64k` -21.0%）、`TokioTaskGroup` 读写锁并发 `spawn`、`Scheduler` 无锁 `AtomicU64` 实例 ID、`Email` `IdlePool` 锁外 Drop 过期连接、`SQLx` 条件时钟采样。

### Testing & CI

- 重做 HTTP 并发合并与缓存边界夹具（受控门控 + `capacity_bypass` 断言），消除 7 处 `TcpListener` 1ms 轮询与 1s 固定 sleep，迁移 `jwt_codec_tests.rs` 至 `tests/jwt_codec/`。
- 合并纯逻辑小 target 至 `tests/core.rs` 并合入 `redis_serde` 至 `tests/redis.rs`，为单 gate `axum`/`scheduler`/`jwt` 试点 `[[test]] required-features`；抽取共享原子 `Cargo.lock` 缓存并补齐根 manifest 全 feature 完整性校验；补齐 `telemetry`/`time`/`http`/`axum`/`tokio`/`email`/`sqlx` 高风险覆盖率盲区。
- 接入 `cargo-nextest`、`cargo-llvm-cov`、5 域独立 `criterion` 基准、`cargo-deny` 与 `cargo-semver-checks`；CI 拆出独立 `package` job 与 `feature_matrix` 17 共享组（3 shard）+ 第 18 组独立 job，并保留 MSRV 全量 `--all-features` 测试。

### Documentation

- 同步更新 `README.md`、`AGENTS.md`、`docs/architecture.md`、`docs/module-map.md`、`docs/develop.md`、`docs/examples/time.md` 及项目审查 Skill；新增 `SECURITY.md` 与 `CONTRIBUTING.md`。
- 更新 [README.md](README.md) 与 [docs/examples](docs/examples/) 中的版本引用至 `3.3.0` / `3.3`。

## [3.2.0]

### Refactored

- 全面优化内部热路径的内存分配与所有权移交，保持公共 API、feature 隔离与运行时语义不变：消除 `Axum`、`Config`、`Crypto`、`Email`、`FS`、`HTTP`、`JWT`、`Logging`、`Redis`、`Scheduler`、`SQLx`、`Telemetry`、`Time` 及通用 `utils` 中的冗余 `.clone()`、临时容器分配与重复扫描。
- 以借用视图与单遍处理替代中间缓冲，包括 `JWT` 标准声明原文借用提取、`FormatUtils::mask` / `mask_email` 单遍游标切片、`AesKey` 定长枚举与栈上随机填充、`ConfigValue` 反序列化键借用、`Time` 模板强类型分段渲染与 `SQLx` 零分配参数匹配。
- 收紧内部模块可见性与生命周期守卫实现，并同步补全、校对相关内部结构与处理阶段注释。

### Documentation

- 更新 [README.md](README.md) 与 [docs/examples](docs/examples/) 中的版本引用至 `3.2.0` / `3.2`。

## [3.1.0]

### Changed

- 将 crate `edition` 与 `rustfmt.toml` 排版风格统一更新为 `2024`（`rust-version = "1.95"` 保持不变），并同步适配源码与测试中的 `let` 链、测试环境变量 `unsafe` 块及对应排版重排；公共 API 与运行时语义不变。

### Refactored

- 优化测试套件与验证 harness 执行效率：`feature_matrix` 与 `docs_examples` 按 manifest 哈希缓存 `Cargo.lock` 并复用共享 target 目录，`feature_matrix` 并发预热 `cargo tree` 查询并合并部分负向探针；`log_global` 并发执行隔离的子进程用例；本地模拟服务在释放时主动关闭活动连接，并收紧测试超时与轮询间隔。

### Documentation

- 更新 [README.md](README.md) 与 [docs/examples](docs/examples/) 中的版本引用至 `3.1.0` / `3.1` 及 Edition `2024`。

## [3.0.0]

### Fixed

- 严格邮箱校验接受大小写混合的 Punycode 顶级域名；严格国际手机号校验拒绝带多余国内拨号前缀的输入。
- 同步 HTTP 读取正文时将裸 `UnexpectedEof` 归为连接中断；透明解压器只报告解压失败时仍归为 `Other`。同步 SMTP 识别 Unix 阻塞读写超时。
- Axum 限流的 429 响应返回一个 `Retry-After` 头。秒数取上游截断值加一，避免客户端过早重试；剩余等待恰为整秒时会多提示一秒。
- YAML 流式集合和别名展开遵循加载器设置的深度上限。无类型整数越界返回带键名的 `ValueOutOfRange`。
- 日志过滤器拒绝裸 `warning`、数字级别和显式空级别；带字段条件的 span 选择器可以省略级别，也支持在级别分隔符两侧留空格。
- Unix 下首次轮询 `wait_for_shutdown` 时，缺少 Tokio runtime 会返回 `RuntimeRequired`。自行构建 runtime 时须启用 I/O driver。
- JWT 下游同时启用 `rust_crypto` 和 `aws_lc_rs` 时，宿主尚未选择 provider 会得到 `InvalidConfig { field: "crypto_provider" }`。显式选择后，原有 codec 可继续签发和验签。两种 provider 都将无效的 EC 公钥点归为 `UnsupportedKeyFormat`，有效公钥遇到不匹配的签名时返回 `InvalidToken`。
- 调度器取消任务时校验任务所属实例。Cron 拒绝连写的月份和星期名称，并修正墙钟与单调时钟的采样顺序，避免过早触发回调。
- Redis 异步单机客户端的并发调用共享同一次首连结果，下一次命令可在失败后重试。Cluster 按解码后的凭据比较节点。命令和事务按服务端错误码识别 `CROSSSLOT`，包括事务中止时驱动保留的子错误。
- SQLite 的 `memdb` VFS 使用单连接内存库策略；驱动解码后含 NUL 的文件名在建立连接前返回配置错误。

### Compatibility

- `TimeUtils` 的 `_jiff` 方法参数类型升级为 `jiff` 1.x 的 `Date` 与 `DateTime`。直接构造并传入
  这些日期类型的下游项目需把 `jiff` 依赖升级到 1.x。
- MiniJinja 3 直接插值 Rust 固定数组和元组时使用圆括号，并在比较时区分元组与列表。需要沿用列表
  表示或比较行为时，在传入的上下文中使用 `Vec`。模板中的除法遇到零除数时，`FormatUtils::template`
  返回传入的默认文本；未提供默认文本时返回 `None`。
- `config-yaml` 升级到 `serde-saphyr` 2.2 后，必填列表和映射的空值请写作 `[]` 和 `{}`。显式 `null` 或空字段仍可读入 `Option`，结果为 `None`。无类型读取时，`0X1F` 会保留为字符串，需要整数时可写作 `0x1F`。

### Dependencies

- 更新以下直接依赖的版本下限：
  - 跨主版本：`minijinja` 3.1、`serde-saphyr` 2.2、`jsonwebtoken` 12、`jiff` 1.0、`croner` 5.0.1。
    保留调度器的单值步进语法和夏令时回拨不重放规则。
  - 同主版本线：`uuid` 1.29.3、`time` 0.3.55、`tokio` 1.54.1、`tokio-util` 0.7.20、
    `tower-http` 0.7.1、`sqlx` 0.9.1、`redis` 1.8.3、`ureq` 3.5.2、`reqwest` 0.13.5、
    `lettre` 0.11.24、`toml` 1.2.3、`serde` 1.0.229、`serde_json` 1.0.154、`encoding_rs` 0.8.44、
    `regex` 1.13.2、`aes` 0.9.4、`aes-gcm` 0.11.1、`rand` 0.10.4、`zeroize` 1.9.2、`itoa` 1.0.19、
    `phonenumber` 0.3.10、`strfmt` 0.2.6、`url` 2.5.9、`futures-timer` 3.0.4。
  - 开发依赖 `rustls` 的声明下限更新为 0.23.46。
- 项目 MSRV 仍为 1.95；本机验证使用 Rust/Cargo 1.100.0。

## [2.1.0]

### Compatibility

- 使用 `panic = "abort"` 的调度器宿主需迁移到 `Scheduler::with_time_runtime`，并用同一个调度器实例注册任务。原先自行创建的 runtime 即使启用了时间，也会返回 `RuntimeRequired`。这是为了避免在缺少计时驱动时探测导致进程终止。`panic = "unwind"` 的宿主可继续使用现有计时 runtime。

### Fixed

- Axum 捕获 panic 时仅记录固定错误分类，500 响应和中间件日志均不回显 panic 消息。仅启用 `axum-tower-http` 时也保留原有的错误事件。
- 异步 SMTP 将配置时限应用于整次传输。等待最终回复超时或取消时直接释放在途连接，不自动重发。同步和异步发送都要求 DATA 的最终回复为 2xx；同步 SMTP 继续使用各次命令的 I/O 时限。
- HTTP 合并请求头时先排除被覆盖的默认项，再检查最终集合的容量和敏感头唯一性。响应仍可包含多个 `Set-Cookie`。完成缓存逐出队首时直接更新索引和正文计数。
- 无类型 JSON 在下游启用 `serde_json/arbitrary_precision` 时仍区分小数与普通对象，超出 `i64` 的整数字面量返回范围错误。JSON/YAML 数组借用字段名，dotenv 注释和行号支持 CR、LF 与 CRLF。
- JWT 按通过预算检查的原始 JSON 签发。验签后，标准声明和业务字段读取同一份 payload，保留 `u128`、`i128` 精度。下游启用 `serde_json/arbitrary_precision` 时，数字仍按标量计入嵌套预算。
- AES-GCM 与 AES-CBC 在最终输出缓冲区内完成加密，随机 IV 容器格式与显式 IV 接口保持兼容。
- SQLite 根据实际文件名识别临时库和内存库，包括 `sqlite:file:` 和 `sqlite:%3Amemory%3A`。这些数据库固定使用单连接，保留已提交的表直到连接关闭。
- Redis `HGETALL` 的同步和异步入口接受 RESP2 扁平数组及带可选属性的 RESP3 map，保留字段顺序与二进制值，拒绝畸形回复。失效队列只在需要等待时查找下次到期时间。

## [2.0.0]

### Compatibility

- 保留 1.2 的公共类型、方法签名、canonical path 和 feature 集合；默认生产依赖仍为空，
  edition 2021 与 MSRV 1.95 不变。下游将依赖版本要求从 `1.2` 更新为 `2.0` 后可沿用现有调用。
- 普通 `FsUtils::copy_file` / `copy_file_async` 现在在 I/O 前拒绝词法相同的源与目标，稳定返回
  `FsError::PairIo { operation: "copy_file", kind: InvalidInput, .. }`；异步入口也先检查该参数。
  这不包含 canonicalize、硬链接或 TOCTOU 防护。
- HTTP 基地址及带查询参数的便捷入口会在 URL 规范化前拒绝空输入、ASCII 控制字符和超长输入；
  authority 中的空用户信息（如 `http://@host/`）也会在被解析器删除前拒绝。先前可能被 URL
  后端删除或改写的非法输入不再被接受，路径和查询参数中的 `@` 仍合法。带首尾空格的 `//host`
  也按跨主机相对地址拒绝，避免在基地址解析时绕过原有限制。
- Redis Cluster 的 `DEL` / `MGET` / `MSET` 多 key 操作在发送前检查 hash slot 并返回 `CrossSlot`，
  落实原文档的同 slot 契约；不再由上游库拆分为可能部分成功的跨 slot 操作。
- SQLx 默认关闭底层语句及慢语句日志，避免 SQL 字面量绕过本库脱敏；本库的结构化事件继续保留。
  这不承诺控制所有第三方诊断，也不影响调用方自行使用 SQLx 原生接口。

### Fixed

- Axum 全局并发限制改用共享 permit，多个路由、HTTP 方法和 fallback 共同遵守同一上限；
  服务在 shutdown future 首次 poll 前取消时保留关闭通知，避免后台 future 及其捕获资源遗留。
  宿主关闭 future panic 后返回 `BackgroundTask` 并进入 `Abandoned`，不再误报为正常停止。
- SMTP 根据实际返回的 4xx/5xx 状态分类认证失败与服务器拒收，修复其被错误归为 `Network`；
  错误仍不包含原始响应或凭据。
- TOML 无类型解析直接转换真实节点，保留与内部日期标记同名、转义后的用户键及其兄弟字段；
  日期作为字符串标量处理，不再额外消耗容器深度。整数范围、进制、浮点及语法错误分类保持一致。
- JWT 从 EC PKCS#8 的 `AlgorithmIdentifier` 读取曲线，修复合法 P-384 私钥标量中恰含 P-256
  OID 字节时的误判；完整密钥有效性仍由后端验证，PKCS#8 支持范围不变。
- 内存 SQLite 的单连接池禁用自动空闲/寿命回收及 checkout 前 ping，避免正常池管理丢失数据库；
  显式关闭或真实连接故障仍可能丢失内存数据，普通数据库池策略不变。
- Redis 锁获取后的 guard 保存向上取整到毫秒的实际 TTL，与发送到 Redis 的值及续租后的状态一致。
- Tokio TaskGroup 先在门闩内登记计数、再锁外提交，修复已关闭 runtime 同步析构任务时的重入死锁；
  任务仍拥有的捕获资源完成析构前保留 tracker 计数，返回值生命周期仍由调用方管理。
- Scheduler 将容量预留与任务提交分开，完成、取消或关闭后不会重新发布任务；用户任务析构和
  abort 不在登记锁内执行。Cron 首次触发使用注册时确定的 deadline，首 poll 晚到不再重新等待。

### Refactored

- Config 分离加载器、公开值树及 serde 预算访问器；FS 分离共享校验、同步执行及异步执行。
- HTTP 分离客户端配置与去重策略；Axum 分离服务编排、关闭状态与 Tower/Governor 适配。
- Redis 分离同步池管理与拓扑装配，复用批量输入校验；SQLx 分离池生命周期与查询执行；
  Scheduler 分离任务登记与时间策略。新增实现模块均保持私有。
- HTTP/Axum 集成用例按职责移入同名目录，保留原 test target 和进程隔离；文件取消回归改用
  明确的阶段通知，修正 Redis live 用例的重复锁 key 与并发释放竞态，live 测试仍单独运行。
- HTTP JSON 测试服务显式将 accepted socket 切回阻塞模式，修复 Windows 下请求数据稍晚到达
  时的 `WouldBlock` 竞态；原读取超时与 JSON 错误断言保持不变。

### Documentation

- 将六类已确认个人风格集中到 `docs/rules/personal.md`，由 AGENTS 要求必读；AGENTS、架构、
  模块映射、审查 Skill 与开发命令重新明确归属，重构流程保留旧测试基线和新回归证据。
- 同步示例依赖到 2.0，JWT 示例实际执行签验与初始化；补充配置类型错误、SMTP 空闲池、
  HEAD 空响应与异步 TLS 错误粒度的实际边界，并完善本次触及源码的定义及步骤注释。

## [1.2.0]

### Added

- 新增独立 `redis-invalidation` feature，开放
  `redis::{RedisInvalidationQueue, RedisInvalidationConfig, RedisInvalidationEnqueue}`：显式注入
  `RedisClient`，按键去重、待处理容量、数量/UTF-8 键字节分批，以及调用方配置的超时和有限退避重试。
  同键再次入队刷新重试预算，旧失败不覆盖新请求；容量不计在途批次，满队列拒绝新键，重试回队满时
  丢弃。worker 惰性启动，需要启动但无 runtime 时返回分类错误并保留待处理键，最后拥有者释放请求 abort；
  不保证持久投递、强一致或超时/取消后命令未执行。该 feature 包含 `redis-async + tokio`，不改变默认依赖树。
  每批处理后让出执行权，避免本地立即失败与零退避重试持续占用 runtime 线程。

## [1.1.0]

### Added

- 默认新增 `tree::{build_forest, TreeNode, TreeBuildError}`：泛型 ID/排序值，验证重复 ID、缺失父节点、
  自环、独立环与深度边界，以显式栈完成森林构建和可失败后序转换。
- 默认新增 `concurrency::{KeyedAdmission, KeyedPermit, AdmissionError}`：克隆共享状态、同键 Busy
  优先、总容量限制、锁中毒 Unavailable 与 Drop 释放；零容量拒绝新准入。
- `tokio` 新增 `TokioTaskGuard<T>`，接管单个 `JoinHandle` 并在 Drop 请求 abort；不等待任务完成，
  不改变 `TokioTaskGroup` 的协作取消及 Drop 契约。
- 新增独立 `secure-random` feature 与 `CryptoUtils::secure_random_bytes/digits/hex`；复用系统随机源、
  Hex 编码和 `CryptoError`，数字保留前导零并无偏采样，随机源/长度/可报告分配失败返回错误。
- 默认新增 `FormatUtils::escape_html` 和 `replace_placeholders`：HTML 五字符转义与借用标记表的
  单次字面替换；不自动混用转义与替换，不改变可选模板引擎行为。
- `sqlx-postgres` 新增原生 SQLx 错误的 `is_postgres_transaction_conflict`，识别 40001/40P01；
  任一 SQLx driver 新增 `SqlxError::is_infrastructure_unavailable`，仅分类既定的池/网络/超时错误。
  分类不执行或保证业务可安全重试，也不额外暴露数据库诊断。

### Fixed

- Scheduler 在注册阶段拒绝无法表示的一次/固定间隔首次 deadline，返回 `InvalidSchedule` 且
  不占用任务名额；首次 deadline 从注册时刻计算，避免后台时间加法溢出或启动延迟重置计时。
- HTTP 异步入口显式关闭 gzip、Brotli、deflate 和 Zstd 自动解压，保留下游 reqwest feature
  合并后的原始压缩响应。同步入口保留 ureq：明确下游启用其 gzip/Brotli feature 时会解压响应、
  移除编码/长度 Header，且将读取上限放在解压后的流上，避免合规的小响应因压缩帧开销被截断。

## [1.0.0]

### Added

- 新增稳定的领域模块与工具入口：领域 Client、配置、错误和模型使用
  `axutils::<domain>::Type`，所有 `*Utils` 与工具支持类型使用 `axutils::utils::Type`；新增公开
  `axutils::jwt::JwtCodec` 实例 API。
- 为 Email、HTTP、Redis、SQLx、JWT、Scheduler、Axum、Logging 与 Crypto 的状态型 façade
  增加实例访问器，使初始化后的业务操作通过领域实例完成。
- 新增能力型 feature：`phone-validation`、`template-strfmt`、`template-minijinja`、
  `fs-async`、`fs-temp`、`fs-temp-async`、`config` 及 `config-*`、`email-async`、
  `http-async`、`http-json`、Redis 四层能力、SQLx 三个单 driver 能力、`task-group`、
  `scheduler` 和三个 `axum-*` 扩展能力。
- `RedisUtils::init_async` 的启用条件由 `redis + tokio` 调整为单一能力 feature `redis-async`；
  仍使用调用方的 runtime 异步验证 `PING`/`PONG` 后保存全局客户端，失败或等待期间取消不会占用
  初始化机会，并与同步 `init` 共用一次初始化状态。

### Changed

- crate 根现在只公开领域模块，不再平铺类型；`utils` 叶实现模块改为私有。
- 状态型 façade 收缩为初始化、状态查询和实例访问；业务发送、请求、命令、编解码、调度和日志
  操作改由领域实例或标准 `tracing` 宏承担。Crypto 继续保留无状态 Hex/Base64/MD5 便利方法。
- `http` 现在只包含同步 `ureq + url`，不会再编译 `reqwest`；异步 HTTP 必须显式启用
  `http-async`，JSON/query 能力由 `http-json` 独立控制。
- Redis feature 按同步单机、同步 Cluster、异步单机、异步 Cluster 分层；SQLx 可只启用
  PostgreSQL、MySQL 或 SQLite driver，`sqlx` 作为三 driver 聚合入口。
- `tokio` 只开启 Tokio 工具，不再隐式开启其他领域的异步 API；`scheduler` 单 feature 即提供
  完整调度能力；`axum` 的 Tower、Tower HTTP 与 Governor 能力分别显式启用。
- `chrono`、`time`、`jiff` 的公共方法始终使用后端后缀，API 名称不再随 feature 集合变化。
- 所有最终 feature 现在可以共同构建，`cargo check/test/clippy/doc --all-features` 成为成功契约。

### Breaking

- 删除 crate 根的具体类型、错误和 `*Utils` 重导出，以及公开的 `utils::*_utils` 叶模块路径；
  调用方必须迁移到领域模块或 `axutils::utils` canonical path。
- 删除 Email、HTTP、Redis、SQLx、JWT、Scheduler、Axum、Logging 与 Crypto 状态型 façade 上的
  业务方法镜像；调用方先取得实例，再调用领域 API。
- 删除 provider-only feature：`serde`、`strfmt`、`minijinja`、`libphonenumber`、`lettre`、
  `serde-saphyr`、`toml`、`rust-ini`、`chrono_tz`、`croner`、`tokio-util`、`tower`、
  `tower-http`、`tower_governor`、`tempfile` 和 `tempfile-async`。
- 删除 `mimalloc`、`rpmalloc` feature 及 library 级全局 allocator 注册；最终 binary 应自行选择
  并声明唯一的 `#[global_allocator]`。
- 删除仅在启用单个时间后端时存在的无后缀方法；调用方必须使用 `*_chrono`、`*_time` 或
  `*_jiff` 后缀 API。

## [0.1.3]

### Added

- 新增 `redis + tokio` 下的 `RedisUtils::init_async`，使用调用方的 runtime 异步验证 `PING`/`PONG`
  后保存全局客户端；失败或等待期间取消不会占用初始化机会，与同步 `init` 共用一次初始化状态。

### Changed

- `RedisUtils::init` 在保存全局客户端前同步连接 Redis 并发送 `PING`，只有收到 `PONG` 才成功；
  连接、认证、超时或命令失败会返回错误，异常响应返回 `Transport(Protocol)`，失败不占用
  初始化机会。调用沿用现有超时配置并阻塞当前线程；已初始化时直接返回 `AlreadyInitialized`，
  不访问新目标。`RedisClient::new` 仍保持惰性构造，异步连接也仍在首次异步命令时建立。

## [0.1.2]

### Added

- 为 `axum + tokio` 新增 `AxumApp::<S>::create_router`、泛型
  `AxumUtils::create_router<S>` 和 `AxumUtils::create_app`，分别创建保留 missing-state 类型的原生空
  `axum::Router<S>` 与空 `AxumApp<()>`；这些工厂只组装内存对象，不读取全局 server、不 bind、
  不创建 runtime 或访问网络。

## [0.1.0]

### Added

- 为默认可用的 `FormatUtils` 新增 `mask` 多段 Unicode 字符范围脱敏和 `mask_email` 邮箱本地
  部分脱敏；通用方法支持自定义或默认 `****` 替换串，邮箱默认从第 4 位开始并支持自定义一基
  起始位置，本地部分比起始位置短时全部脱敏；非法范围与无法安全拆分的邮箱返回 `None`。

- 新增仅在 `chrono + chrono_tz + tokio + croner` 完整组合下导出的 `Scheduler`、
  `SchedulerConfig`、`TaskSchedule`、`TaskId`、`SchedulerError` 与一次初始化的
  `SchedulerUtils`；支持有界的一次、固定间隔和显式 IANA 时区六段 cron 任务，同一任务 callback
  串行执行，取消和关闭为非阻塞取消请求。调度器使用调用方启用了 time driver 的 Tokio runtime，
  不创建 runtime、不调用 `block_on`、不接管 signal，也不负责持久化、业务重试或 callback 超时；
  `croner` 保持直接依赖的同名 provider feature，单独启用不会导出调度器 API。
- 新增 `tokio` feature 下的 `TokioConfig`、`TokioUtils`、稳定错误/关闭原因和显式 runtime
  build/run；新增 `tokio + tokio-util` 的线性化关闭 `TokioTaskGroup`。普通异步入口继续使用
  调用方 runtime，runtime/channel/thread/task-group grace 均有有限配置边界。
- 新增 `axum + tokio` 的 `AxumApp`、`AxumServer`、`AxumUtils` 与共享单次运行/关闭状态机；
  支持延迟全局/匹配 route layer、loopback/listener/地址入口和协作式 graceful drain。新增同名
  `tower`、`tower-http`、`tower_governor` provider feature，提供 fail-fast 503、内部 request ID、
  脱敏 trace、CORS、timeout、body limit、panic 捕获及 peer/显式 unchecked forwarded IP 限流，
  governor limiter 由 server clone 共享并在 serve 生命周期内定期清理 stale key；
  不承诺 TLS、HTTP/2、强制 drain deadline 或 trusted-proxy CIDR 验证。

- 新增 `tracing` feature，为 HTTP、Redis、SQLx、邮件、配置、JWT 和 AES 初始化/外部 I/O
  提供脱敏结构化事件；新增依赖它的 `logging` feature，提供显式一次性的 `LogUtils` 同步无
  ANSI subscriber，支持标准输出、文件、双输出和 Never/分钟/小时/天轮转；不记录 URL、凭据、
  正文、SQL、bind、Redis key/value/token 或配置原文；支持通过 `with_directives` 配置 EnvFilter
  target 规则和通过五个等级方法发出 `axutils::log` 消息；`lettre=off,rustls=off` 等规则由调用方
  显式传入，不是库内固定默认值；初始化不自动读取 `RUST_LOG`、不支持运行时 reload，输出目标和
  过滤器配置错误分别返回 `InvalidConfig { field: "output" }` 与
  `InvalidConfig { field: "filter" }`，文件日志不负责历史 retention。
- 建立按 feature 组织的 Rust 工具库；默认 feature 为空，不会自动引入第三方依赖。
- 新增默认可用的 `FsUtils` 与 `FsError` 文件系统能力：提供查询、创建、浅层列举、受限读取、
  写入/追加、普通文件复制、直接 `rename` 移动和删除；同时启用 `tokio` 后提供带 `_async` 后缀的
  异步入口。检测到实际内容或直接子项超过上限时返回稳定错误，`create_file` 不覆盖已有目标，`copy_file`
  拒绝目录、符号链接和其他非普通文件；异步入口要求调用方提供 Tokio runtime，库不创建 runtime、
  不调用 `block_on`，也不承诺安全根、抗 TOCTOU、原子写或递归删除回滚。详见 `docs/examples/fs.md`。
- 扩展文件系统能力：新增默认可用的 `FsUtils::copy_file_with` 串行流式块处理 API、可选累计
  输出上限、checked 输入/输出/块统计和保留原始处理器错误的 `FsTransferError`；`tokio` feature
  追加异步 GAT 处理器入口，异步 future 由调用方 runtime 驱动，取消可能留下部分目标。新增独立
  `tempfile` 与 `tempfile-async` features，提供显式 `FsTempConfig`/`FsUtilsContext`、
  `FsTempFile`/`FsTempDir`、`FsAsyncTempFile`/`FsAsyncTempDir` 拥有型 wrapper、
  `FsTempError`、同步 `close` 与异步 `drop_async`；不修改进程级临时目录，不因单独启用
  `tokio` 导出临时 API，也不提供未经后端保证的 `cleanup_async`/persist 抽象。异步
  `drop_async` 正常路径使用后端异步清理，取消或隐式 Drop 仍按后端同步 Drop 后备语义处理，
  清理错误不从该入口返回。
- 新增 `PathUtils`，提供绝对路径判断、当前工作目录和可执行文件路径获取，以及不访问文件系统的多路径词法拼接。
- 新增 `TimeUtils`，提供当前 Unix 时间戳获取能力；通过独立的 `chrono`、`time` 或 `jiff` feature
  提供日期、日期时间和固定 UTC 偏移格式化能力。
- 新增 `FormatUtils`，提供将秒数格式化为中文持续时间的默认能力；通过 `serde` 与 `strfmt` 或
  `minijinja` feature 组合提供运行时模板渲染，并通过
  `FormatUtils::template(template, context, default, engine)` 显式选择 `TemplateEngine::Strfmt`
  或 `TemplateEngine::MiniJinja` 模板后端；缺少 `serde` 或未启用任何模板后端时不导出该统一
  入口和 `TemplateEngine`。
- 新增 `ConvertUtils`（`src/utils/convert_utils.rs`；整数、浮点和 UUID 的领域实现位于
  `src/convert/`），通过独立的 `itoa`、`ryu`/`zmij` 和 `uuid` feature
  提供整数、`f32`/`f64`、UUID 与字符串之间的标准解析和高性能格式化；格式化同时提供调用方
  buffer 的借用型入口、直接追加到已有 `String` 的入口和拥有型字符串入口，双浮点后端通过
  `FloatFormat` 显式选择，不自动启用其他公共 feature。
- 新增 `RegUtils`，在 `regex` feature 下提供常见/严格电子邮箱和中国大陆手机号码格式校验；同时启用
  `libphonenumber` feature 后提供国际 E.164 手机号码校验。
- 新增 `RandomUtils`、`LetterCase` 和 `RandomRangeError`，在 `rand` feature 下提供 ASCII 随机字符串、
  `i64` 闭区间和有限 `f64` 范围随机数能力。
- 新增 SMTP 邮件能力，在 `lettre` feature 下提供 `EmailConfig`、`EmailMessage`、`EmailClient`、
  `EmailUtils`、`EmailError` 等类型；支持多个独立客户端、同步连接池和一次初始化的单默认账号入口。
- 新增 `tokio` feature 下的异步邮件发送能力；异步邮件要求调用方同时启用 `lettre` 和 `tokio`，并自行
  提供 Tokio runtime。
- 新增统一的配置文件读取能力：`ConfigLoader`（`src/config/`）与静态便捷入口 `ConfigUtils`
  （`src/utils/config_utils.rs`），支持 JSON、YAML、TOML、INI 和 `.env`（dotenv）五种格式。`serde`
  feature 下即可读取 JSON 与自实现的 `.env`；YAML、TOML、INI 分别需要额外启用 `serde-saphyr`、
  `toml`、`rust-ini` feature。每种格式都提供无类型 `ConfigValue`（点号路径访问，例如
  `"server.tls.port"`）与有类型 `serde::Deserialize` 两条读取路径，共享同一套文件大小
  （1 KiB–16 MiB，默认 1 MiB）上限；JSON/TOML/YAML/INI 的无类型读取以及 YAML/INI 的有类型
  读取使用统一的嵌套深度上限（1–256，默认 64），JSON/TOML 有类型读取使用各自后端的递归保护。
- 新增 `serde,tokio` feature 组合下的异步配置文件读取：`ConfigLoader` 提供
  `load_value_async`/`load_async`，`ConfigUtils` 提供 `load_value_async`/`load_async`/
  `load_value_as_async`/`load_as_async`；异步读取复用现有格式解析、大小上限、BOM、UTF-8、深度、
  `.env` 回退和错误脱敏语义；配置读取本身使用 Tokio 的 `fs`/`io-util` 能力，共享的 `tokio`
  feature 还因 HTTP/Redis 使用 `rt`/`sync`/`time`，crate 不创建 runtime。
- 新增 `CryptoUtils`（`src/utils/crypto_utils.rs`）与 `crypto` 模块（`src/crypto/`），提供内存
  数据的十六进制、Base64、MD5 和 AES 编码/摘要/加解密能力。十六进制编解码
  （`hex_encode`/`hex_encode_upper`/`hex_decode`）与 `TextEncoding::Utf8` 文本编解码不依赖任何
  第三方 crate，在任何 feature 组合下（含无 feature）都默认可用；`CryptoUtils`、`CryptoError`
  基线变体（`OddHexLength`/`InvalidHex`/`TextDecodeInvalid`/`OutputTooLarge`）与 `crypto`/
  `crypto_utils` 模块同样默认导出。
  - `base64` feature 提供 `Base64Alphabet`、`Base64Options`（`STANDARD`/`STANDARD_NO_PAD`/
    `URL_SAFE`/`URL_SAFE_NO_PAD` 四种组合）与 `base64_encode`/`base64_encode_text`/
    `base64_decode`/`base64_decode_text`；解码严格拒绝非规范填充、非法字符和非零尾随比特。
  - `md5` feature（实际启用 crates.io 上的 `md-5` crate，别名映射为 `dep:md5`，**不是**同名的
    旧 `md5` crate）提供 `md5`/`md5_hex`/`md5_text`/`md5_hex_text`。
  - `aes` feature（聚合 `aes`/`aes-gcm`/`cbc`/`zeroize` 四个内部适配依赖）提供 `AesKey`、
    `AesKeyBits`、`AesMode`（`Gcm`/`CbcPkcs7`）和可独立销毁的 `AesCipher` 实例；同时提供
    `CryptoUtils::aes_init`/`aes_init_from_bytes`/`aes_is_initialized`/`aes_mode` 一次初始化的
    进程级 AES 入口，以及不再逐次传入密钥/模式的 `aes_encrypt`/`aes_decrypt`/
    `aes_encrypt_with_iv`/`aes_decrypt_with_iv`/`aes_encrypt_hex`/`aes_decrypt_hex`。同时启用
    `aes` 与 `base64` 后额外提供对应的 `aes_encrypt_base64`/`aes_decrypt_base64`。支持
    AES-128/192/256、随机 IV/nonce（容器布局为 `iv || 密文(|| tag)`）与调用方显式提供 IV/nonce
    两条路径；新增的 `CryptoError::NotInitialized`/`AlreadyInitialized` 仅在 `aes` 下导出。
  - `encoding_rs` feature 为 `TextEncoding` 追加 `Gbk`/`Gb18030`/`Big5`/`ShiftJis`/`EucKr`/
     `Windows1252` 六个 legacy 编码变体，供 Base64/MD5 的 `*_text` 入口使用。
- 新增独立 `jwt` feature 下的 JWT JWS 能力：提供 `JwtAlgorithm`、拥有型
  `JwtSigningKey`/`JwtVerificationKey`、`JwtConfig`、`JwtValidation`、脱敏 `JwtError` 和一次初始化的
  `JwtUtils`；支持 HS256/384/512、RS256/384/512、PS256/384/512、ES256/384 与 Ed25519，支持泛型
  claims、标准 `exp`/`nbf`/`aud`/`iss`/`sub` 验证以及明确的 token/claims/key 资源上限。
- 新增独立 `http` feature 下的 HTTP 客户端能力：提供同步 `HttpClient`、`HttpUtils`、请求/响应、
  Header、重试和去重策略类型；同步使用 Rustls `ureq`，同时启用 `tokio` 后追加基于 Rustls 的异步
  `reqwest` 入口。客户端默认不启用压缩能力，关闭系统代理、自动重定向和隐式重试，执行总时间与请求/响应
  大小受限，并提供安全方法默认 single-flight 与显式完成缓存。

- 新增 `http + serde` 下的三参数 Serde 便捷 HTTP 方法：`get`、`post`、`delete`、`patch`、
  `put`、`options`、`head` 及对应的 `*_bytes` 原始字节入口；方法支持可选 query/JSON body
  和 `HttpRequestOptions` 单次配置，异步版本要求同时启用 `tokio`。
- 新增 HTTP JSON/query 失败的稳定 `HttpError::JsonSerialize`、`QuerySerialize`、
  `JsonDeserialize` 错误分类，以及 `HttpResponse::into_body` 和受 `serde` feature 守卫的
  `HttpResponse::json`。
- 新增独立 `redis` feature 下的 Redis 能力：`RedisConfig`、可 Clone 的 `RedisClient`、
  `RedisError`/`RedisTransportErrorKind`、`RedisTransaction` 和一次初始化的 `RedisUtils`；
  提供惰性 r2d2 单机/Cluster 连接池、受限 MessagePack 值 API、raw 字节 API、批量命令、
  TTL/counter/list/set 及单机 `MULTI`/`EXEC` 事务。第一阶段只接受 `redis://`，不提供 TLS、
  Cluster 事务、WATCH/CAS 或无界 keys/scan；Cluster 跨 slot 错误统一映射为 `CrossSlot`。
- 新增 `RedisClient::try_lock`、`RedisLockGuard`、`RedisLockGuard::release`/`renew` 以及
  `RedisUtils::try_lock`，提供单 Redis 逻辑主节点/单 Cluster 拓扑的单键租约锁：使用 OS
  CSPRNG token、24 小时以内 TTL 和 token 校验 Lua `EVAL`，锁丢失时返回 `Ok(false)` 而不
  删除新持有者的锁；同步和异步 guard 的远端释放均由显式 `release` 入口负责，隐式 `Drop`
  依赖 TTL 兜底。
- 新增 `redis,tokio` 组合下的 `_async` Redis 命令和独立事务通道；异步连接惰性初始化，
  不创建 Tokio runtime、不调用 `block_on`，调用方必须提供 runtime。Redis feature 直接启用
  专用 `serde` 依赖但不自动启用项目公共 `serde` feature。
- 新增 `redis,tokio` 组合下的 `RedisAsyncLockGuard`、`RedisClient::try_lock_async`、
  `RedisUtils::try_lock_async` 及异步 `release`/`renew`；异步 guard 的 `Drop` 不发起网络
  操作，取消和 runtime 关闭路径依赖 TTL 兜底。既有 `set_nx_with_expiry`/raw 变体仍是
  通用 NX 写入原语，不记录锁所有者或自动释放，普通 `delete`/`pexpire` 也不校验 token。
- 新增 `sqlx + tokio` 组合下的 SQLx Any 能力：提供 `SqlxConfig`、可 Clone 的 `SqlxClient`、
  一次初始化的 `SqlxUtils`、脱敏 `SqlxError`、原生 Any row/query result/transaction 类型别名，
  以及 PostgreSQL、MySQL/MariaDB、SQLite 的参数化查询、映射/标量读取、事务和优雅关闭入口。
  连接数、获取超时和 `fetch_all` 行数均有本地上限；SQLite 内存 URL 默认单连接；不配置 TLS、
  不创建 Tokio runtime、不调用 `block_on`，Any driver 默认注册要求本 crate 是进程中唯一注册方。
- 新增互斥的 `mimalloc` 和 `rpmalloc` allocator feature，分别使用可选的 `mimalloc 0.1.52`
  与 `rpmalloc 0.2.2` 依赖注册唯一 Rust 全局分配器；不启用时保持目标平台默认分配器。由于
  `axutils` 是 library，启用后会影响依赖它的最终 Rust binary；已有 `#[global_allocator]` 的
  应用或递归依赖不得重复启用，两个 allocator feature 同时启用会以编译错误拒绝。native
  构建需要目标平台的 C toolchain；Windows 的 rpmalloc 路径还需要 SDK 提供 `Advapi32` import
  library。

### Changed

- Redis 单键租约 guard 的同步和异步 `Drop` 不再 checkout 连接池或发送 Redis 命令，也不
  创建 runtime、线程或后台任务；显式同步/异步 `release` 入口是唯一可观察的远端释放主路径。
  正常退出、panic unwind、取消或 runtime 关闭时，未显式释放的锁最多残留到获取时或
  最近一次成功续租后的有效 TTL 到期，TTL 上限为 24 小时。这是从旧有同步 `Drop` 最佳
  努力释放到 TTL 兜底的可见行为变化；依赖隐式释放的调用方应迁移到显式入口。
- `TimeUtils` 新增五个 `try_timestamp*` `Result` 入口和稳定的
  `TimeError::BeforeUnixEpoch` 错误分类；系统时钟早于 Unix 纪元时推荐入口返回错误而不
  panic。原有五个时间戳入口保留返回签名和纪元前 panic 语义，并统一标记为 `deprecated`，
  调用方应迁移到对应的 `try_` 入口。
- SQLx 依赖升级到 `0.9.0` 并改用 `sqlite-bundled` feature；这是一次 breaking 迁移。`SqlxClient`/
  `SqlxUtils` 的 query/query_as/query_scalar 入口现在遵循 SQLx 0.9 的 `SqlSafeStr` 约束：静态
  SQL 字面量可直接传入，经过审计的动态 SQL 必须由调用方显式包装 `sqlx::AssertSqlSafe`，用户数据
  应优先使用 `.bind(...)`；SQLx Any 查询类型的 `AnyArguments<'q>` 也已迁移为无生命周期参数的
  `AnyArguments`。直接使用原生 SQLx 类型的下游应同步升级到 SQLx 0.9.x，并将 SQLite feature
  从 `sqlite` 调整为 `sqlite-bundled`。
- HTTP 异步依赖升级到 `reqwest 0.13.4` 并改用 `rustls` feature：未预安装进程级 Rustls
  `CryptoProvider` 时使用 AWS-LC provider，并通过 `rustls-platform-verifier` 使用目标平台系统
  信任库；同步 `ureq 3.4.0` 继续使用 Rustls、`ring` 和静态 `webpki-roots`。这改变了 HTTP 的
  provider/root 与跨平台证书前提，但仍禁止 native-tls/OpenSSL，不提供跳过证书或 hostname 校验
  的入口；调用方需要在目标平台验证系统 CA。ureq 3.4 的 TLS `InvalidData` 错误现在归类为
  `HttpTransportErrorKind::Tls`，避免证书/hostname 拒绝被误报为普通连接失败。
- `rand` 可选依赖从 `0.9` 升级到 `0.10.2`；`RandomUtils` 的公开入口和语义保持不变，Redis
  租约锁内部改用 rand 0.10 的 `SysRng`，仍只使用操作系统 CSPRNG 生成锁 token，不启用公共
  `RandomUtils` feature。
- 当前最低支持 Rust 版本从 1.88 提升为 1.95；使用 Rust 1.88—1.94 的下游项目需要先升级工具链。edition、依赖版本和 feature 边界未因本次 MSRV 调整改变。
- `HttpError` 和 `HttpTransportErrorKind` 现在标记为 `#[non_exhaustive]`；这是对下游穷尽匹配
  的兼容性约束，调用方匹配 HTTP 错误时必须保留 wildcard，以允许后续增加脱敏错误分类。
- HTTP 配置 builder 的字段均可省略；`HttpConfig::default()` 和空 builder 可以直接构造配置，
  默认提供 30 秒请求总超时、10 秒连接超时和最多 3 次（包括首次请求）网络尝试。未设置
  `base_url` 时，相对 URL 会返回 `HttpError::InvalidUrl`；即使配置了基地址，请求自身的绝对
  HTTP/HTTPS URL 也始终优先。
- HTTP single-flight key 不再把请求级 timeout 纳入匹配条件；相同请求可以共享 leader 的网络
  结果，而每个 follower 仍按自己的 timeout 等待，超时只返回 `CoalescedWaitTimeout`，不会取消
  leader。
- `HttpError::Transport.exhausted` 现在只在已达到 `RetryPolicy::max_retries()` 总尝试次数时为
  `true`；不可重试方法、提前到达 deadline 或重试等待超时不会仅因自身原因标记为预算耗尽。
- `RetryPolicy::with_max_retries`、`RetryPolicy::max_retries` 和
  `HttpRequestOptions::with_max_retries` 的数值语义改为“包括首次请求的最大总网络尝试次数”，
  方法名保持不变以兼容现有调用路径；默认值为 3，设置为 1 表示不自动重试，0 不再是有效值。
- `CryptoUtils` 的 8 个 AES 方法改为使用一次初始化的进程级密钥与模式，不再接受显式密钥/模式
  参数；这是破坏性 API 变更。多密钥、多模式或需要可控 `Drop` 清零的调用方应迁移到
  `AesCipher` 实例，或在进程启动时调用 `aes_init`/`aes_init_from_bytes` 后使用新的无密钥参数
  入口。`Base64Options` 仍逐次传入。
- 最低支持 Rust 版本从 1.85 提升为 1.88。原因：新增的 YAML 后端 `serde-saphyr 1.0.0`
  （2026-07-31 发布）声明 `edition = "2024"` 并使用了 let-chains 语法，实测在 Rust 1.85 下无法
  编译（27 个 `E0658` 错误），Rust 1.88（let-chains 稳定化版本）起可正常编译；`toml`（自身要求
  1.85）与 `rust-ini`（自身要求 1.64）不受影响。
- 邮件传输固定使用 Rustls、`ring` 和 `webpki-roots`，支持强制 SMTPS 或强制 STARTTLS，不使用
  native-tls/OpenSSL。
- `tokio` feature 的生产依赖增加 `rt`、`sync` 和 `time`，用于 HTTP 异步客户端的 runtime 检测、
  single-flight 通知和受总时间预算约束的异步退避；crate 仍不创建 runtime 或调用 `block_on`。
- `serde` feature 追加可选的 `serde_urlencoded 0.7.1`，用于 HTTP 快捷方法的 query 编码；
  `http` 不会自动启用 `serde`，因此不改变仅启用 HTTP 时的公共 API 和依赖边界。
- `LogConfig::with_directives` 在初始化前规范化逗号和等号两侧空白，并拒绝 directive 内部空白，
  使带格式空格的 `target = level` 规则按调用方预期生效或返回稳定的 filter 配置错误。
- `redis` 单 feature 只启用同步连接池与 Cluster 所需的 redis-rs 子 feature；异步
  `cluster-async`、`connection-manager`、`tokio-comp` 子 feature 改由 `tokio` 对 Redis 的弱依赖
  映射在 `redis + tokio` 组合下启用，避免同步用户编译无公共 API 可用的异步依赖。
- HTTP 准备请求时直接移出调用方已经拥有的请求体，同步发送尝试借用同一缓冲区；
  `HttpResponse::into_body` 在响应体未被缓存或 single-flight 共享时直接取回底层 `Vec<u8>`，仅在
  确有共享引用时复制，降低大请求/响应的峰值内存和复制开销。
- Redis `ValueTooLarge` 的错误文本不再把批量项数或事务命令数误标为字节，`limit` 的单位改为
  随具体操作语义解释。

### Fixed

- JSON 无类型解析会关闭 `serde_json` 较小的默认递归限制，严格执行 `ConfigLoader` 的
  `max_depth` 1–256 预算；超过预算稳定返回 `DepthLimitExceeded`，不再在 128 层处提前落入
  通用解析错误。JSON 有类型解析仍保留重复键预扫描和后端递归保护。
- HTTP 配置存在 `base_url` 且请求使用跨 origin 绝对 URL 时，不再继承默认
  `Authorization`、`Cookie` 或 `Set-Cookie`，避免把默认凭据发送到另一个 origin；请求上显式设置
  的敏感 Header 仍按调用方意图发送。
- `.env` 插值的逐次追加和解析后累计 key/value 现在受 `max_bytes` 限制，超限返回新增的
  `ConfigError::ExpandedValueTooLarge`，避免短配置通过链式重复引用产生指数级 CPU/内存占用。
- Redis 同步/异步事务遇到已完整读取的普通服务端命令错误时保留可复用连接，只在协议、网络、
  连接、超时或关闭状态下淘汰连接，避免可重复的 `WRONGTYPE` 等错误造成持续重连；异步
  multiplexed connection 没有主动 liveness probe，未知失效连接可能被下一次事务试用一次后
  才按传输错误淘汰。
- SQLx 全局初始化的 OnceLock 竞争输家即使 `close_async` 清理失败，也始终返回
  `SqlxError::AlreadyInitialized`；启用 `tracing` 时仅记录脱敏的清理错误类别，不用清理错误
  替换公共竞争结果。
- 配置无类型 JSON 与有类型 JSON 均拒绝任意嵌套层级的重复对象键；TOML 无类型转换在遇到内部日期时间伪表时先完整消费当前映射，并将同名的合法用户表保留为表，不再因提前返回丢弃同层字段或误判用户数据。
- HTTP 同步与异步响应读取在追加数据块前检查响应体上限，避免超限数据造成上限之外的瞬时缓冲区扩容。
- HTTP 完成缓存同时遵守请求侧和响应侧的 `Cache-Control: no-store`/`no-cache` 指令，避免调用方明确禁止缓存的请求被写入完成缓存。
- 配置读取的 YAML 后端显式固定有限的别名回放预算（总回放事件最多 1,000,000 次、单个 anchor
  最多展开 10,000 次）；INI/`.env` 类型化读取在违反 serde map 访问顺序时返回错误，不再触发
  内部 panic。
- 配置解析拒绝 JSON 根值后的尾随非空内容；INI section 构建遵守配置的嵌套深度上限；`.env` 插值
  变量名遵守 `[A-Za-z_][A-Za-z0-9_]*` 规则。
- JWT 解码将空 payload 或空 signature 统一归类为 Header/三段结构错误，返回
  `JwtError::InvalidHeader { field: "segments" }`，与其他三段结构错误保持一致。
- Redis 同步连接池健康检查不再在 checkout 时隐式发送 `PING`；协议、网络和超时类命令错误
  会标记连接为不可复用，避免将可能处于未知状态的连接重新放回池中。
- Redis Cluster 的结构化 `CROSSSLOT` 错误码现在与文本形式保持一致，统一映射为
  `RedisError::CrossSlot`，避免误分类为普通服务端错误。
- Redis 集群无法找到可用节点和 RESP3 协商失败现在分别稳定映射为
  `Transport(Connection)` 与 `Transport(Protocol)`，不再落入不明确的 `Other` 分类。
- Redis 异步 Cluster 事务现在会在 runtime 检查前稳定返回 `UnsupportedMode`，不会因调用方
  未处于 Tokio runtime 而误报为 `RuntimeRequired`。

### Security and compatibility

- 邮件配置、邮件头和正文执行大小及控制字符校验；错误信息不会回显密码、主题、正文、用户名、完整主机名
  或地址。
- HTTP 只接受 HTTP/HTTPS URL，拒绝用户信息、Header 注入和超限请求/响应；同步入口拒绝在 Tokio runtime
  中阻塞，异步入口要求调用方提供 runtime；错误不回显 URL、Header 值、请求体、响应体或第三方传输文本。
- HTTP 默认不启用压缩能力，关闭代理、重定向和隐式重试；同步端的下游解压边界见 1.1.0 Fixed。
  默认只对 GET/HEAD/OPTIONS 重试有限的传输失败与瞬态
  状态码，非幂等方法必须显式允许。完成缓存只保存满足安全 Header、请求/响应缓存指令约束的 2xx GET/HEAD。
- 不支持明文 SMTP、机会式 STARTTLS、跳过证书校验、自签名证书、企业私有 CA relay、附件、抄送/密送、
  DKIM、OAuth2、自动重试、后台队列或邮件接收。
- `RandomUtils` 不承诺密码学安全随机数，不应用于密码、令牌或密钥生成；不可信输入的随机字符串长度应由调用方限制。
- 配置读取的错误类型不回显配置文件的原始内容、解析出的值或原始出错行文本；文件大小采用
  `Read::take` 流式截断而非依赖 `fs::metadata`，避免 TOCTOU 及命名管道一类特殊文件耗尽内存。
- YAML 后端显式设置别名展开预算（`serde-saphyr` 的 `Budget`/`AliasLimits`）以防御别名炸弹
  （billion laughs）类拒绝服务输入；TOML 语法本身禁止重复键，JSON/YAML 显式配置或检测为拒绝重复键，
  INI 与 `.env` 由本 crate 检测重复键，五种格式在该点上统一拒绝同一作用域的重复键。
- `MD5` 是摘要算法，已存在实用碰撞攻击，不提供不可逆加密或抗碰撞安全性；**禁止**用于密码存储、
  数字签名、证书、防篡改校验、内容寻址或任何对抗性场景，仅适用于输入不受攻击者控制的非对抗性
  一致性校验（如内部缓存键、去重）。
- `AesMode::CbcPkcs7` **不提供完整性认证**，密文可被篡改且存在 padding oracle 风险；新系统应使用
  `AesMode::Gcm`，CBC 仅用于与旧系统互操作，且必须由上层协议自行提供认证。通过最小长度检查后，
  认证失败、填充非法或 CBC 密文非整块等解密失败统一映射为单一的 `CryptoError::Decrypt`，不区分具体
  原因；低于绝对最小长度的输入返回 `CryptoError::CiphertextTooShort`。
- AES-GCM 随机 96-bit nonce 在同一密钥下的安全消息数上限约为 2^32；`aes_encrypt_with_iv`/
  `aes_decrypt_with_iv` 把 nonce/IV 唯一性责任交给调用方，重用 nonce 会破坏机密性与完整性。
- `AesKey` 内部密钥字节在 `Drop` 时清零（`zeroize`）；`AesCipher` 实例丢弃时会触发该清零，
  `Debug` 只输出模式和密钥位数，不提供导出密钥字节的公开方法。`CryptoUtils` 的全局
  `OnceLock` 与进程同寿命，正常退出前不会触发 `Drop`，全局密钥会常驻内存；需要可控密钥生命周期
  的调用方必须使用 `AesCipher`。随机源仅使用操作系统随机源，失败返回 `CryptoError::RandomSource`，
  不 panic、不回退到非密码学随机源。
- `CryptoError` 不回显明文、密文、密钥、IV、摘要或原始文本内容，仅包含必要的初始化状态、长度、位置
  偏移和编码名称等非敏感信息；
  Base64/十六进制/AES 的可检查输出长度溢出或分配失败统一返回 `CryptoError::OutputTooLarge`。
- 修正 `TextEncodeUnmappable.position` 的语义为 `encoding_rs` 返回的已读取 UTF-8 字节数；AES
  随机密钥材料、`AesCipher` 实例中的密钥、加解密临时缓冲和便捷编码路径中的中间密文在使用后
  或错误返回前清零，减少敏感数据残留在可复用堆内存中的风险；`CryptoUtils` 全局单例是进程级
  常驻状态，不承诺在进程退出前清零。
- `TextEncoding` 的文本编解码严格失败，不做静默字符替换；`Gbk` 编码器无法输出 GB18030 的 4 字节
  序列，WHATWG 标准中 ISO-8859-1/Latin-1 映射为 `Windows1252`。
- `.env` 的 `${VAR}` 插值优先使用文件中已解析的键，找不到时可选择性回退到进程环境变量（默认允许，
   可通过 `ConfigLoader::with_env_substitution(false)` 关闭）；未定义变量返回错误而不会静默替换为
   空字符串；本 crate 只读取文件与（可选）进程环境变量，不写入、不合并、不修改进程环境。这些语义与
   `dotenv`/`dotenvy` 存在已知差异，不声称与其完全兼容。
- JWT 的 Header 只允许固定的 `typ`/`alg`，不支持 `none`、算法降级、动态 key 路由或 JWE 加密；
  claims 在签名验证前后均受重复键、深度、成员、数组元素和大小限制。`JwtError`、key、config 和
  全局 codec 不回显 token、claims、secret、PEM、私钥或第三方原始错误；全局 key 与进程同寿命且
  不支持 reset、轮换、JWKS、撤销、黑名单或重放保护。`jwt` 自身只启用 `rust_crypto` backend；
  通过 feature unification 引入第二个 jsonwebtoken backend 的 provider 竞争不在本 crate 保证范围内。
