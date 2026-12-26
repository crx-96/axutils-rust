---
name: review-rust-library-change
description: 实现、重构或审查 axutils 4.0 多子包 Rust 代码、调整 feature/依赖/公共 API/错误脱敏/并发安全/性能优化，或执行统一锁步同版本发版前核验时使用；纯概念问答、外部文档措辞润色或单行注释微调不触发。
---

# axutils 4.0 Rust library 变更与验收

本 Skill 规范 `axutils` 4.0 Workspace 的实现、重构、审查与发版前核验流程，跨工具中立，不依赖任何宿主私有工具或本机全局 Skill。
执行前先遵守 [AGENTS](../../../AGENTS.md) 与 [personal](../../../docs/rules/personal.md)；具体命令与环境配置集中在 [develop](../../../docs/develop.md)。

## 按影响按需加载参考

| 当前改动影响面 | 阅读参考 | 重点核验的证据 |
| --- | --- | --- |
| 分层 DAG、子包职责、公共入口、正交 feature 与依赖 | [Workspace 与 Feature](references/workspace-and-features.md)、[架构基线](../../../docs/architecture.md)、[模块映射](../../../docs/module-map.md) | 四层单向 DAG、`xtask check-deps`、默认零第三方依赖、编译期门控 |
| 错误脱敏、`GlobalCell`、并发、I/O、内存清零与性能 | [运行时安全与性能](references/runtime-safety-and-perf.md) | `ErrorMeta` 全链路脱敏、`Zeroize`、无锁外 I/O、有界排空与惰性观测 |
| 测试体系、离线替身、宿主机限流预算、覆盖率与发版 | [验证与资源预算](references/verification-and-budget.md)、[开发与验收](../../../docs/develop.md) | 单 `tests/it.rs`、`nextest` 分组、`xtask check-docs`、覆盖率水线与锁步同版本发布 |

## 可执行流程

1. **界定归属与基线**：确定受影响的子包、分层（L0–L4）与公共契约，先运行受影响子包的现有回归测试，区分代码缺陷、测试问题与环境阻塞。
2. **先定边界再实现**：严守 `L4 -> L3 -> L2 -> L1 -> L0` 单向 DAG 与 `default = []`；不引入 `*Utils` 空壳、裸 `OnceLock` 业务单例、`< 25` 行透传壳或 `> 450` 行混杂巨石文件；同步/异步客户端正交拆分且无 `_async` 后缀。
3. **补齐安全与回归**：核验输入校验、预算上限、`ErrorMeta`（`Display`/`Debug`/`source()` 全链路脱敏）、`Zeroize` 自动擦除、取消/超时清理与 `maybe_start_timer!`；网络与协议测试优先复用 `axutils-testkit` 离线替身。
4. **分级验证与文档同步**：按改动范围定向运行 `fmt`、最小与全 feature 测试、`clippy -D warnings`、`rustdoc -D warnings`、`cargo xtask check-deps`、`cargo llvm-cov`；涉及示例时运行 `cargo xtask check-docs`，并同步 API doc、[模块映射](../../../docs/module-map.md) 与 [CHANGELOG](../../../CHANGELOG.md)。
5. **发版前锁步核验**：升版本时核对根 `Cargo.toml` 的 `[workspace.package].version` 与 `[workspace.dependencies]` 16 个内部子包标准 SemVer 版本号同步一致，走完 `cargo deny check`、`cargo package --list` 与 `cargo publish --workspace --dry-run`。

## 常见借口与正确做法

| 常见借口 | 正确做法 |
| --- | --- |
| “`--all-features` 过了，顺手跳过 `--no-default-features` 和单 feature 测试” | 必须分别验证 `--no-default-features`、关键单 feature 与 `--all-features`，防止门控遗漏或反向拉入重依赖 |
| “先用 `OnceLock` 或建一个 10 行透传文件凑合，后面再整理” | 业务全局状态一律使用 `GlobalCell<T>`，文件按职责边界拆分，拒绝透传空壳与不可卸载单例 |
| “本机缺工具或权限不足跳过测试，但代码看着没问题，先记通过” | 严禁把跳过或环境阻塞记为通过；如实报告未验证范围与环境原因 |
| “只改了一个子包，发版只改根 `[workspace.package].version` 就行” | 全仓 17 个发布包采用统一锁步同版本，必须同步更新 `[workspace.dependencies]` 中 16 个内部子包版本号（不用 `=` 死锁） |
| “底层 `io::Error` 放进 `Error::source()` 方便排查” | `Display`/`Debug`/`source()` 均须全链路脱敏，仅保留标准 `io::ErrorKind`，绝不暴露底层原始错误对象 |

## 审查输出标准

基于源码、`Cargo.toml`、`cargo tree`、测试与覆盖率实测数据，明确区分四类结论：
- **必须修复的缺陷**：给出触发条件、源码位置、影响路径与回归测试要求；
- **规范与边界偏差**：指出违反的 DAG、脱敏、依赖隔离、锁步版本或文件粒度约束；
- **可选改进建议**：说明收益与代价，不将主观偏好升级为阻断项；
- **未验证范围**：如实列出未运行的平台、MSRV、live 服务或 feature 组合。
