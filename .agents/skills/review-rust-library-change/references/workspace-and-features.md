# Workspace 分层、公共 API 与正交 Feature 审查参考

本参考用于核验 `axutils` 4.0 多子包拓扑、公共 API 形态、依赖白名单与 feature 隔离契约。

## 四层单向 DAG 与成员角色

- **L0**：`axutils-core`（默认零外部第三方依赖，仅可选 `tracing`、`zeroize`）。
- **L1**：`axutils-codec`、`axutils-text`、`axutils-time`、`axutils-crypto`（仅可依赖 L0 或被白名单允许的
  默认零依赖同层编解码原语，默认零第三方依赖）。
- **L2**：`axutils-jwt`、`axutils-fs`、`axutils-config`、`axutils-log`、`axutils-rt`（仅可依赖 L0–L1
  及架构允许的低层支撑包，禁止循环依赖）。
- **L3**：`axutils-scheduler`、`axutils-http`、`axutils-redis`、`axutils-sql`、`axutils-email`、`axutils-axum`、`axutils-image`
  （仅可依赖 L0–L2，同层互不依赖）。
- **L4**：根门面 `axutils`（纯模块重导出与 `?/tracing` 弱依赖级联，零业务实现代码，默认零第三方依赖）。
- **内部非发布包（`publish = false`）**：`axutils-testkit`（跨子包离线协议替身）、`xtask`（元数据/文档/live 编排）。

所有 18 个发布包（17 个业务子包 + L4 根门面 `axutils`）均继承根 `Cargo.toml` 的 `[workspace.package]`
与 `[workspace.lints]`，采用**统一锁步同版本（`version.workspace = true`）**，声明最小 `package.include`，
并配置 `[package.metadata.docs.rs]`。

## 公共 API 与 Feature 隔离契约

- **废除旧 3.x 空壳**：严禁新增或保留 `*Utils` 空单元结构体；直接导出领域自由函数、强类型配置/构建器与
  正交客户端（如 `HttpClient`/`AsyncHttpClient`、`RedisClient`/`AsyncRedisClient`、`EmailClient`/`AsyncEmailClient`、
  `SqlClient<DB>`/`AnySqlClient`），方法名不带冗余 `_async` 后缀。
- **正交 Feature 与编译期防误配**：
  - 全部发布子包与根门面一律 `default = []`；
  - 可选 feature 不得隐式反向拉入无关重依赖（例如 `axutils-crypto/base64` 绝不可拉入 `aes`，
    `axutils-http/async` 零 `ureq` 依赖，`axutils-fs/async` 不启用 `tokio/fs`）；
  - 配置项对应的执行层若受 feature 控制（如 `axutils-axum` 的 `max_body_bytes`/`service_timeout`/`max_concurrency`），
    未启用对应 feature 时必须在编译期隐藏 setter，绝不允许“配置成功但静默不生效”。
- **已退役同质依赖禁令**：工作区严禁重新引入已淘汰的直接依赖（`chrono-tz`、`ryu`、`regex`、`r2d2`、
  `futures-timer`、`async-tempfile`）；相关禁令由 `cargo xtask check-deps` 自动门禁校验。
- **Docs.rs 门控标注**：所有受 feature 门控的公共模块、类型、变体与方法须配套 `#[cfg_attr(docsrs, doc(cfg(...)))]`。

## 核查清单

1. 运行 `cargo xtask check-deps --verbose` 确认全部工作区成员与 DAG 规则 0 违规。
2. 用 `cargo tree -p <pkg> --no-default-features --edges normal` 与单 feature 组合确认无意外传递依赖。
3. 核对 `--no-default-features`、各单 feature 及 `--all-features` 均可独立通过编译、测试与 `clippy -D warnings`。
