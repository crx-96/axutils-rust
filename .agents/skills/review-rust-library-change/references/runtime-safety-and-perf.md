# 运行时安全、错误处理、并发与性能审查参考

本参考用于核验 `axutils` 4.0 各子包的错误契约、全局状态生命周期、脱敏清零、并发取消与热路径性能。

## 统一错误契约与全链路脱敏

- **ErrorMeta 统一实现**：每个业务子包定义 `#[non_exhaustive] pub enum <Domain>Error` 并实现
  `axutils_core::error::ErrorMeta`（`category()`、`error_code()`、`is_retryable()`、`is_timeout()`）；
  `is_retryable()` 必须诚实区分瞬时故障与永久性配置/认证/协议错误，避免误导上层死循环重试。
- **全局状态错误分离**：业务错误枚举严禁包含 `NotInitialized` 与 `AlreadyInitialized`，统一由
  `axutils_core::cell::GlobalError` 承载。
- **全链路脱敏红线**：`Display`、`Debug` 与 `std::error::Error::source()` 均严禁暴露密钥、密码、Token、
  连接 URL、文件路径、SQL/请求正文或未经脱敏的底层第三方错误对象；I/O 与信号错误仅保留标准 `io::ErrorKind`，
  `Error::source()` 默认返回 `None`（除非显式指向工作区内已脱敏错误类型）。

## 全局状态与敏感内存生命周期

- **GlobalCell 替代裸 OnceLock**：所有进程级全局入口统一基于 `axutils_core::cell::GlobalCell<T>`，
  支持 `init`、`get`、`replace`、`take` 显式卸载清零、纯标准库异步单飞 `get_or_try_init_async` 以及
  线程/异步任务级测试作用域覆盖 `with_scoped` / `with_scoped_async`。
- **凭据与密钥清零**：密码、对称密钥、临时随机缓冲与展开轮密钥使用 `axutils_core::secret::{Secret, SecretString,
  SecretBytes, Zeroize, Zeroizing}` 或底层 `zeroize` feature 确保离开作用域/卸载时自动擦除；
  构造器配置字段私有化并在 setter 阶段即时校验（拒绝绕过校验的裸 `pub` 字段）。
- **无 Unsafe 基线**：所有发布子包在 crate 根强制声明 `#![cfg_attr(not(test), forbid(unsafe_code))]`。

## 并发、I/O、取消与性能护栏

- **无锁外 I/O 与防死锁**：网络连接、集群握手、池建连与异步单飞初始化严禁持 `Mutex`/`RwLock` 跨越 `.await`；
  锁中毒恢复使用 `unwrap_or_else(PoisonError::into_inner)`，防止 `Drop` 路径二次 panic。
- **有界资源与优雅停机**：
  - 所有读取、解码、嵌套深度（如 JSON/TOML/YAML/JWT 深度预算）、并发连接、重试次数与排空时长（如
    `AxumServer` 的 `drain_timeout`、`Scheduler` 的 `shutdown_graceful`）均须有显式有限上界；
  - 异步操作缺少 Tokio runtime 时跨平台统一返回明确错误（如 `RuntimeRequired`），避免隐式 panic；
  - 流式处理禁止循环内逐块 `flush`，异步文件操作合并为单次 `spawn_blocking`。
- **热路径与惰性观测**：
  - 密码学轮密钥、时间模板、Base64 引擎等在构造期预展开或编译期常量化；
  - CSPRNG、短字符串与拒绝路径优先栈缓冲直写与零分配；
  - 统一使用 `axutils_core::telemetry::{maybe_start_timer!, record_operation_event!}`，未启用 `tracing`
    feature 时零开销，启用后受 `Level` 门控避免无订阅者时的无效时钟系统调用。
