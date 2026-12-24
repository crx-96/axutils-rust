# 验证与用户文档

测试的目录和进程隔离见 [架构基线](../../../architecture.md#测试组织)，
检查命令与运行条件见 [develop](../../../develop.md)。本主题维护验收语义与用户文档要求。

## 验证依据

选择能检验原问题和受影响契约的验证：单元测试关注正常、边界、错误、资源上限和平台分支；
集成测试通过 canonical 公共路径覆盖跨模块、错误传播与全局并发；编译 fixture 检验可见性和
能力隔离；`cargo tree` 检验依赖边界；doctest 和 Markdown harness 检验公开示例。
现有测试已覆盖的行为可复用，新增用例以捕获回归或缺失契约为目的，避免复述实现。

快速、领域、完整非 live 和发布前检查的命令及适用范围集中在 develop。公共 API 或 feature
变化时关注正向与相关负向证据；跨模块、共享边界或影响难以收敛时扩大到组合和完整验证。
`cargo-nextest` 仅用于加速常规单元/集成测试，不跑 `feature_matrix`/`docs_examples` 且不替代
`cargo test --doc`；`cargo-llvm-cov` 输出排除 `tests/`/`benches/` 的趋势汇总与 LCOV，用于识别
契约覆盖盲区；`cargo-semver-checks` 与 `cargo-deny` 守住公共兼容与依赖合规边界。
检查范围服务于实际风险，不为节省步骤省略关键回归，也不把每次局部变化扩展为全库审计。
适用检查通过后，有新改动、失败或未解决疑点时再扩大或重复。

Feature matrix、Markdown harness 的组织、代码块 metadata、MSRV 检查及运行方式集中在
[develop](../../../develop.md)。审查时核对正向 API 可用、负向失败匹配目标诊断，文档代码块有
完整枚举、显式 feature/直接依赖语义；未闭合 fence、未声明的活动 `cfg` 和敏感值不能静默通过。

## 文档、CHANGELOG 与发布包

- API doc 按接口需要说明用途、参数、返回、错误、feature、限制和副作用；语言及定义/步骤的
  注释要求见 [personal](../../../rules/personal.md#中文与注释)，这里重点核对契约准确性。
- `docs/examples/<domain>.md` 使用 canonical path 和语义 feature，覆盖领域模型、典型流程、
  错误/安全/runtime 边界，保持私有实现路径的封装。
- README 提供定位、短示例、feature 概览和文档链接；module map 维护职责、路径、feature 和
  文档映射，方法细节留在 API doc，减少重复维护。
- 开发命令和流程变化时更新 develop 对应层级，普通实现修改沿用现有命令文档。
- 外部 I/O 示例使用保留域名/占位凭据，以 `no_run` 或无副作用的构造示例避免执行真实 I/O。
- 可执行示例的核心调用应在渲染后可见，隐藏行用于导入、包装和收尾。标为可运行的示例确实执行
  关键调用和断言；仅声明未调用的 `example` 函数只能提供编译证据。文档验收检查 Rustdoc 的警告、
  公共项缺失说明、示例编译与运行，不能只检查存在注释或生成了 HTML。
- 当前版本的用户可见 API、feature、行为、错误、安全及 runtime/资源所有权变化记入 CHANGELOG；
  测试组织、性能 harness、规则和纯文档整理通常不记入。用户明确要求记录重构全貌时，可附简短
  的结构与维护摘要，仍需区分纯移动、错误修复和需要下游注意的兼容性变化。
- 发布包以 `package.include` 中的库源码、用户文档及发布元数据为准；包含与排除项在 develop
  的发布前检查维护，发布及版本操作的授权边界见 AGENTS。
