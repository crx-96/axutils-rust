# axutils 项目协作入口

本仓库为 `axutils` 4.0 Cargo Workspace 通用 Rust library，包含 **17 个发布业务子包（L0–L3）**、
**1 个 L4 根聚合门面 `axutils`** 及 **2 个内部非发布工程包（`axutils-testkit`、`xtask`）**。
版本、edition、MSRV、feature 与依赖以根 [Cargo.toml](Cargo.toml) 为准，用户明确要求优先于项目偏好。

## 项目个人规则（必读）

每次开始本项目任务、切换到本项目或恢复上下文时，先读取 [personal 个人规则](docs/rules/personal.md)。
该要求适用于所有工作目录且跨工具中立，不要求协作者安装本机全局 Skill；同任务内未变化的内容可复用。

## 4.0 架构与公共契约红线

- **四层单向 DAG**：严格遵守 `L4 -> L3 -> L2 -> L1 -> L0`，严禁同层循环依赖或低层反向引用高层；
  L0 `axutils-core`、L1/L2 默认零外部第三方依赖子包及根门面 `--no-default-features` 保持零第三方依赖契约，
  由 `cargo xtask check-deps` 强制门禁。
- **公共 API 与全局状态**：彻底废除 `*Utils` 空单元结构体与业务层裸 `OnceLock` 单例；领域能力以
  自由函数或强类型客户端（同步/异步正交拆分、无 `_async` 后缀）直接导出，全局单例统一基于
  `axutils_core::cell::GlobalCell<T>`（支持 `take`/`replace`/`with_scoped`/`get_or_try_init_async`）。
- **错误脱敏与内存清零**：所有领域错误枚举标注 `#[non_exhaustive]` 并实现 `axutils_core::error::ErrorMeta`
  （不含 `NotInitialized`/`AlreadyInitialized`，由 `GlobalError` 承载）；`Display`、`Debug` 与
  `Error::source()` 全链路脱敏，绝不泄露密钥、凭据、URL、业务值或原始底层错误；敏感凭据使用
  `Secret`/`Redacted` 与 `Zeroize` 自动擦除；生产代码强制 `#![cfg_attr(not(test), forbid(unsafe_code))]`。
- **可观测性门控**：统一使用 `axutils_core::telemetry::{maybe_start_timer!, record_operation_event!}`，
  未启用 `tracing` feature 时零开销，启用后仅发射脱敏结构化字段。

## 按任务定位

| 需要决定或核对的内容 | 维护位置 |
| --- | --- |
| 个人语言、注释、文件粒度与协作偏好 | [personal](docs/rules/personal.md) |
| Workspace 分层、公共入口、依赖方向与状态边界 | [架构基线](docs/architecture.md) |
| 各子包能力、正交 feature 与实现位置 | [模块映射](docs/module-map.md) |
| 实现、重构、审查与发版前核验流程（触发条件见下） | [Rust library 审查 Skill](.agents/skills/review-rust-library-change/SKILL.md) |
| Workspace/feature、安全/性能、验证预算判断依据 | `.agents/skills/review-rust-library-change/references/` 下对应主题参考 |
| 验证命令、nextest 分组、live 环境与统一同版本发布流程 | [开发与验收](docs/develop.md) |
| 使用示例与版本演进记录 | 源码 API doc、[示例](docs/examples/)、[CHANGELOG](CHANGELOG.md) |

**Skill 触发条件**：涉及源码实现/重构/审查、feature/依赖调整、公共 API、错误/并发/安全性能语义或发版前核验时，
读取 `.agents/skills/review-rust-library-change/SKILL.md` 并按影响加载对应参考；纯概念问答、措辞润色或规则维护
仅检查原意、归属与链接，不无故触发全仓编译。

## 本机防卡顿与发布交付纪律

- **定向验证与资源预算**：宿主机（16C/22T、32 GB；6 P-Core）下，`.cargo/config.toml` 不硬编码 `[build] jobs`
  （尊重开发者个人 `~/.cargo/config.toml` 或 `CARGO_BUILD_JOBS`，避免高并发触发发热降频），根 `Cargo.toml`
  统一配置 `debug = "line-tables-only"`、`codegen-units = 32` 与第三方 `debug = false`，`.config/nextest.toml`
  默认 `test-threads = 4` 及四分组限流，子 `cargo` 进程优先沿用环境变量 `CARGO_BUILD_JOBS`（不读取 `~/.cargo/config.toml`
  的 `[build] jobs`，未设置时默认回退 `4`）；局部修改优先定向验证受影响子包，避免并发拉满 CPU 或磁盘 I/O。
- **工具链与门禁**：依赖图检查走 `cargo xtask check-deps`，文档示例检查走 `cargo xtask check-docs`；
  覆盖率水线为 L0/L1 ≥ 90%、L2/L3 ≥ 82%。
- **凭据与外部边界**：`config/` 为本地忽略凭据目录，真实密钥、账号与地址严禁进入代码、测试、日志或文档。
  Docker 守护进程为共享资源，受控外部服务经 `cargo xtask live-env [up|down|status]` 编排，仅清理本次
  测试容器，严禁退出 Docker Desktop 或执行 `wsl --shutdown`。
- **统一锁步同版本与发布边界**：18 个发布包固定采用统一锁步同版本（`version.workspace = true`，同步更新
  根 `Cargo.toml` 的 `[workspace.package].version` 与 `[workspace.dependencies]` 中 17 个内部子包标准
  SemVer 版本，不用 `=` 死锁），完整步骤见 [开发与验收](docs/develop.md)。不提交根 `Cargo.lock`；改版本、
  切工具链、连接真实服务、发布或推送均需明确授权。交付须如实列出变更、验证结果、未运行项与剩余风险。
