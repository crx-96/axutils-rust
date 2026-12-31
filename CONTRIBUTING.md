# 贡献指南（Contributing）

感谢关注并参与 `axutils` 4.0 的维护与改进。提交变更前，请先阅读 [AGENTS.md](AGENTS.md)、[个人规范](docs/rules/personal.md)、[架构基线](docs/architecture.md) 与 [开发与验收](docs/develop.md)。

## 核心开发原则

1. **严守四层单向 DAG 与零第三方依赖基线**：遵循 `L4 -> L3 -> L2 -> L1 -> L0` 依赖方向，全部 18 个发布包均保持 `default = []`，可选外部依赖必须挂载在正交 feature 下，严禁重新引入已退役依赖（`chrono-tz`/`ryu`/`regex`/`r2d2`/`futures-timer`/`async-tempfile`）。
2. **遵循 4.0 公共契约**：不引入 `*Utils` 空单元结构体或业务层裸 `OnceLock`；全局单例基于 `axutils_core::cell::GlobalCell<T>`，业务错误实现 `ErrorMeta` 并确保 `Display`/`Debug`/`Error::source()` 全链路脱敏，生产代码强制 `#![cfg_attr(not(test), forbid(unsafe_code))]`。
3. **代码风格与文档注释**：遵守工作区 `clippy::absolute_paths = "deny"` 与 `rustfmt` 格式要求；公共 API 注释聚焦契约/预算/示例，内部注释聚焦“Why 与非显式不变量”，避免 `< 25` 行透传空壳与 `> 450` 行混杂巨石文件。
4. **先验证后提交**：修复缺陷前先补齐失败回归测试；优先复用 `axutils-testkit` 离线协议替身；性能优化须附 `criterion` 基准对比数据。
5. **凭据隔离**：`config/` 为本地忽略配置边界，严禁将真实密钥、账号、邮箱或私网地址写入代码、测试、日志或文档。

## 本地定向验证与门禁

局部改动优先针对受影响子包运行验证，再执行工作区门禁：

```powershell
# 定向子包验证
cargo fmt -p <pkg> -- --check
cargo test -p <pkg> --no-default-features --offline
cargo test -p <pkg> --all-features --offline
cargo clippy -p <pkg> --all-targets --all-features --offline -- -D warnings
cargo llvm-cov -p <pkg> --all-features --summary-only --offline

# 工作区级门禁
cargo xtask check-deps --verbose
cargo xtask check-docs
```

## 统一锁步同版本发布

全工作区 18 个发布包（17 个业务子包 + L4 根门面 `axutils`）统一采用**锁步同版本（`version.workspace = true`）**，`axutils-testkit` 与 `xtask` 标注 `publish = false`。升版本时须同步更新根 `Cargo.toml` 的 `[workspace.package].version` 与 `[workspace.dependencies]` 中 17 个内部子包的标准 SemVer 版本（不用 `=` 死锁），完整发版演练、限流续传与合规核验流程见 [开发与验收](docs/develop.md#五统一同版本发布与合规核验流程)。

如需运行与 Linux CI 一致的容器化验证，可使用 `./scripts/docker-verify.ps1`（Windows）或 `./scripts/docker-verify.sh`（Linux/macOS）。
