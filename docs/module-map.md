# `axutils` 4.0 模块与子包映射

本文档对照各子包真实 `Cargo.toml` 与 `src/lib.rs`，列出全部 20 个工作区成员的层级、内部依赖、正交 feature 与核心导出。

---

## 一、17 个发布业务子包（L0–L3）

| 层级 | 子包（目录） | 内部依赖 | 可选 Feature（均 `default = []`） | 核心导出与职责 |
| --- | --- | --- | --- | --- |
| **L0** | `axutils-core` (`crates/axutils-core`) | 无 | `tracing`, `zeroize` | `cell::GlobalCell`/`GlobalError`、`error::ErrorCategory`/`ErrorMeta`、`secret::Redacted`/`Secret`/`SecretString`/`SecretBytes`、`telemetry::{maybe_start_timer!, record_operation_event!}`、`tree::build_forest`、`concurrency::KeyedAdmission`、`path::*` |
| **L1** | `axutils-codec` (`crates/axutils-codec`) | `axutils-core` | `int`, `float`, `uuid`, `base64`, `charset`, `serde` | `CodecError`、`TextEncoding`、`hex`（默认零依赖）；可选 `int`（`itoa`）、`float`（单引擎 `zmij` + `FloatBuffer`）、`uuid`、`base64`（四变体 + `encode_text`/`decode_text`）、`charset`（6 种 WHATWG 编码）、`serde`（`decimal_i64` / `patch::deserialize_present`） |
| **L1** | `axutils-text` (`crates/axutils-text`) | `axutils-core`, 可选 `axutils-codec` | `phone`, `template-strfmt`, `template-minijinja`, `rand` | `TextError`、`format::{escape_html, replace_placeholders}`、`mask::{mask, mask_email, mask_email_with_parts}`、`duration::seconds_to_human`、`validate::{is_email, is_email_strict, is_phone_cn, is_uuid_hyphenated, has_nul, is_nonblank_no_nul}`；可选 `validate::is_phone`、`template::{TemplateEngine, TemplateError}`、`random::*` |
| **L1** | `axutils-time` (`crates/axutils-time`) | `axutils-core` | `chrono`, `time`, `jiff` | `UnixTimestamp`（含 `checked_add_seconds`/`milliseconds_u64`）、`TimeZoneOffset`、零依赖 `format_unix_seconds`/`format_unix_millis`/`format_unix_micros`/`is_valid_iso_date`、`DateTimeTemplate`（含 `const` 标准模板）、`TimeError`/`TimeFormatToken`/`TimeValueKind`；可选 `format_date`/`format_datetime` 统一对接三大时间库 |
| **L1** | `axutils-crypto` (`crates/axutils-crypto`) | `axutils-core`, `axutils-codec` | `aes`, `base64`, `md5`, `sha256`, `hmac`, `constant-time`, `secure-random`, `global`, `tracing` | `CryptoError`、`TextEncoding`；可选 6 变体预展开 `AesCipher`/`AesKey`/`AesKeyBits`/`AesMode`（`aes+base64` 额外导出 `encrypt_base64`/`decrypt_base64`）、`md5::*`、`sha256::{sha256_bytes, sha256_hex, Sha256Hasher}`、`hmac::{HmacSha256Key, HmacSha256, hmac_sha256, verify_hmac_sha256}`、`constant_time_eq`、`random::{secure_random_bytes, secure_random_digits, secure_random_hex}`、`global_aes()` |
| **L2** | `axutils-jwt` (`crates/axutils-jwt`) | `axutils-core`, `axutils-codec/base64` | `global`, `tracing` | `JwtCodec`（`Clone`、先验签后单遍深度受限解码）、`JwtAlgorithm`（12 种 JWS 算法）、`JwtConfig`/`JwtValidation`、`JwtSigningKey`/`JwtVerificationKey`、`Clock`/`SystemClock`、`JwtError`、`global()` |
| **L2** | `axutils-fs` (`crates/axutils-fs`) | `axutils-core` | `async`, `temp` | `FsError`、同步有界读写/目录/原子写 `write_atomic`、防符号链接安全文件/目录辅助（`require_*_no_symlink`/`ensure_dir_chain_no_symlink`/`prune_empty_ancestors`/`sync_file_and_ancestors`）、双缓冲流式 `transfer`/`copy_file_with`；可选单次 `spawn_blocking` 异步接口、`AsyncReadDir`/`read_dir_async`（零 `tokio/fs`）、`transfer_async` 与基于 `tempfile` 的同步/异步受控临时资源 |
| **L2** | `axutils-config` (`crates/axutils-config`) | `axutils-core`, `axutils-fs` | `yaml`, `toml`, `ini`, `async`, `tracing` | `ConfigError`、`ConfigFormat`、`ConfigValue`（显式栈值树）、`load`/`load_as`/`load_value`/`load_value_as`/`parse`/`parse_value`（JSON/`.env` 默认支持 + 有类型 `DepthBudgetDeserializer`）；可选 YAML/TOML/INI 与异步加载 |
| **L2** | `axutils-log` (`crates/axutils-log`) | `axutils-core/tracing` | 无额外可选 feature | `LogConfig`、`LogFileConfig`、`LogLevel`、`LogRotation`、`LogError`、`#[must_use] LogGuard`（`non_blocking` 异步写盘）、`init_global`、`build_dispatch` |
| **L2** | `axutils-rt` (`crates/axutils-rt`) | `axutils-core` | `signal`, `task-group` | `RtConfig`、`RuntimeFlavor`、`RtError`、`TaskGuard`、`build_runtime`/`run`/`spawn`/`spawn_on`/`spawn_with_guard`/`spawn_blocking`/`with_timeout`/`bounded_mpsc`/`try_current_handle`/`has_runtime`；可选 `wait_for_shutdown`/`ShutdownReason`、`TaskGroup` |
| **L3** | `axutils-scheduler` (`crates/axutils-scheduler`) | `axutils-core`, `axutils-rt` | `global`, `tracing` | `Scheduler`（`new`/`register`/`cancel`/`shutdown`/`shutdown_graceful`/`with_time_runtime`）、`SchedulerConfig`、`TaskSchedule`（Once/Interval/6 段 Cron，基于 `jiff` + `croner`）、`TaskId`、`SchedulerError`、`global()` |
| **L3** | `axutils-http` (`crates/axutils-http`) | `axutils-core` | `sync`, `async`, `json`, `global`, `tracing` | `HttpConfig`/`HttpConfigBuilder`、`HttpHeaders`、`HttpMethod`/`MethodToken`、`HttpRequest`/`HttpRequestBuilder`、`HttpResponse`（`Bytes` 零拷贝）、`RetryPolicy`/`StatusBitmap`、`DeduplicationPolicy`/`DeduplicationMode`、`HttpError`；正交 `HttpClient`/`SyncRequestBuilder` 与 `AsyncHttpClient`/`AsyncRequestBuilder`、`global_sync()`/`global_async()` |
| **L3** | `axutils-redis` (`crates/axutils-redis`) | `axutils-core`, 可选 `axutils-rt` | `sync`, `async`, `cluster`, `cluster-async`, `invalidation`, `global`, `tracing` | `RedisConfig`、`RedisError`/`RedisTransportErrorKind`、`RedisScriptReply`（`eval`/`eval_ro` 与单机/Cluster 非幂等零重试隔离）、`RedisTransaction`、`RedisLockGuard`/`RedisAsyncLockGuard`、`RedisClient`（自研同步池）与 `AsyncRedisClient`、`RedisInvalidationQueue`/`RedisInvalidationConfig`/`RedisInvalidationEvent`、`global()`/`global_async()` |
| **L3** | `axutils-sql` (`crates/axutils-sql`) | `axutils-core` | `postgres`, `mysql`, `sqlite`, `any`, `all-drivers`, `global`, `tracing` | `SqlClient<DB>`（别名 `PgClient`/`MySqlClient`/`SqliteClient`/`AnySqlClient`）、`SqlTransaction<'c, DB>`（及驱动别名）、`SqlConfig`/`SqlDriver`/`SqlStatementLogLevel`（默认关闭 SQLx 原生语句日志，可按需配置普通/慢查询级别与阈值）、`SqlError`/`SqlState`/`SqlTransportErrorKind`（含 `from_sqlx`/`is_unique_violation`）、`is_postgres_transaction_conflict`、`global_{postgres,mysql,sqlite,any}()` |
| **L3** | `axutils-email` (`crates/axutils-email`) | `axutils-core/zeroize` | `sync`, `async`, `global`, `tracing` | `EmailConfig`/`EmailConfigBuilder`/`EmailSecurity`、`EmailMessage`/`EmailMessageBuilder`/`EmailBody`/`EmailAttachment`、`EmailError`/`EmailTransportErrorKind`、正交 `EmailClient` 与 `AsyncEmailClient`（`Semaphore` 有界池）、`global::{global_sync, global_async}()` |
| **L3** | `axutils-axum` (`crates/axutils-axum`) | `axutils-core`, `axutils-rt/signal` | `tower`, `tower-http`, `governor`, `pagination`, `global`, `tracing` | `AxumApp`、`AxumConfig`（`drain_timeout` + 按 feature 真实挂载限额）、`AxumServer`/`AxumServerBuilder`（含 `without_default_concurrency_limit`、`with_governor_cleanup_handle`）、`headers`（Bearer/语言协商/Vary）、`middleware`（逐路由 `RouteTimeoutLayer`、可组合 `governor_layer` 与请求驱动清理）、`ServeOutcome`/`ShutdownHandle`/`ShutdownReason`、`AxumError`、`TimeoutStatus`；可选 `AxumCorsConfig`/`CorsOrigin`、`pagination`（`Pagination`/`Page`/`parse_sort`）、`global_server()` |
| **L3** | `axutils-image` (`crates/axutils-image`) | `axutils-core`, 可选 `axutils-rt` | `jpeg`, `png`, `webp`, `gif`, `bmp`, `tiff`, `ico`, `async` | `ImageFormat`、`ImageLimits`、`ValidatedImageInfo`、`ImageValidationError`（脱敏 + `is_client_error()`）、`validate_image_file`/`validate_image_reader`（流式防炸弹预检 + 完整像素解码，默认零第三方图片依赖）；可选 `async` 导出 `ImageValidationPool` |

---

## 二、L4 根聚合门面与内部工程包

| 角色 | 包名（目录） | 职责与说明 |
| --- | --- | --- |
| **L4 门面** | `axutils` (根 `Cargo.toml`, `src/lib.rs`) | 纯模块重导出（`core`/`codec`/`text`/`time`/`fs` 默认零第三方依赖；其余 12 个按正交 feature 条件导出）与 `?/tracing` 弱依赖级联，零业务实现代码 |
| **内部测试替身** | `axutils-testkit` (`crates/axutils-testkit`, `publish = false`) | 跨子包复用的高保真离线协议替身：`http`（`HttpMockServer`）、`redis`（单机与多端口 `RespClusterMock`）、`smtp`（`SmtpMockServer` + 并发峰值统计）、`sql`（PostgreSQL/MySQL `SqlWireStub`）、`tls`（内置回环测试证书） |
| **内部工具** | `xtask` (`crates/xtask`, `publish = false`) | 工作区门禁与编排：`cargo xtask check-deps`、`cargo xtask check-docs`、`cargo xtask live-env [up\|down\|status]` |

各领域完整使用示例见 [docs/examples/](examples/)。
