# 贡献指南（Contributing）

感谢关注并参与 `axutils` 的维护与改进。提交变更前，请先阅读 [AGENTS.md](AGENTS.md)、[架构基线](docs/architecture.md) 与 [开发与验收](docs/develop.md)。

## 开发原则

1. **保持默认零第三方依赖**：`default = []`，新增外部依赖必须挂在明确的 opt-in feature 下，不得污染默认依赖树。
2. **保护 3.x 公共契约**：保持 `axutils::<domain>::*` 与 `axutils::utils::*Utils` 规范路径、feature 隔离关系、错误分类与脱敏边界不变；破坏性 API 变更仅归属大版本演进。
3. **代码风格与注释**：遵循 `clippy.toml` 路径规范与 `rustfmt` 格式要求；新增或修改的非测试源码在定义与关键阶段保持清晰准确的中文注释。
4. **先验证后提交**：修复缺陷前先补齐失败回归测试；性能优化须基于 `benches/` 基准与分配数据证明收益。
5. **凭据隔离**：严禁将真实邮箱、授权码、数据库/Redis 节点地址或 `config/` 本地配置提交到仓库、日志或文档中。

## 常用本地验证

推荐使用仓库提供的 Docker 隔离验证脚本（与 Linux CI 环境一致）：

```powershell
.\scripts\docker-verify.ps1 quick
.\scripts\docker-verify.ps1 quality
.\scripts\docker-verify.ps1 nextest
.\scripts\docker-verify.ps1 test
.\scripts\docker-verify.ps1 policy
```

Linux / macOS / Git Bash 下对应使用 `./scripts/docker-verify.sh`。
发布包白名单与完整非 live 验证流程见 [开发与验收](docs/develop.md)。
