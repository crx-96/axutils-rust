# 验证流程、离线测试体系、资源预算与发版核对参考

本参考用于约束 `axutils` 4.0 的测试结构、本地防卡顿预算、文档编译验证、覆盖率水线与统一锁步同版本发布门禁。

## 测试二进制收敛与离线协议替身

- **单集成测试二进制**：每个业务子包最多保留 1 个顶层 `tests/it.rs`（复杂子包可在 `tests/it/` 下模块化拆分），
  彻底消除历史 `*_global.rs` / `log_*.rs` 独立进程爆炸，依靠 `GlobalCell::with_scoped` 实现同进程零串味隔离。
- **双层外部协议验证**：
  - 默认离线测试优先复用 `axutils-testkit` 高保真协议替身（`RespClusterMock`、`SmtpMockServer`、
    `HttpMockServer`、`SqlWireStub`），确保无 Docker、无外网环境下即可验证集群重定向、并发池峰值、
    TLS/STARTTLS、重放与 `SQLSTATE` 解析；
  - 真实外部服务互操作通过 `cargo xtask live-env [up|down|status]` 编排 `docker/compose.services.yml`
    （`tmpfs` 限额）按需执行；仅启停清理本次测试容器，严禁关闭共享 Docker Desktop 或 `wsl --shutdown`。

## 宿主机与容器防卡顿并发预算（6 P-Core / 32 GB 宿主机，6 核 / 8 GB WSL2 基线）

- **构建与调试信息**：`.cargo/config.toml` 不硬编码 `[build] jobs` 或链接器路径，避免覆盖个人 `~/.cargo/config.toml` 并发预算；根 `Cargo.toml`
  对 `[profile.dev]` 与 `[profile.test]` 设置 `debug = "line-tables-only"`、`codegen-units = 32` 并对第三方依赖内置 `debug = false`，
  显著降低双端（Windows 宿主机 + Docker Linux 容器）链接内存并避免 Windows 非 ASCII 路径下的 MSVC `D8050`。
- **Nextest 分组限流**：`.config/nextest.toml` 默认与 CI 统一固定 `test-threads = 4`，并按负载特征分槽位预扣：
  - `cargo-subprocess`：`max-threads = 4`, `threads-required = 4`（子 cargo 进程与 `xtask check-docs` 优先沿用 `CARGO_BUILD_JOBS`，默认回退 `-j 4`）；
  - `heavy-fs-io`：`max-threads = 2`（`axutils-fs`/`axutils-config`/`axutils-log`）；
  - `timing-and-net`：`max-threads = 3`（`axutils-scheduler`/`axutils-http`/`axutils-email`/`axutils-axum`/`axutils-rt`）；
  - `docker-live`：`max-threads = 2`。
- **Docker 验证脚本限流**：`scripts/docker-verify.{ps1,sh}` 默认 `--cpus=4 --memory=6g`、`CARGO_BUILD_JOBS=4`、`TEST_THREADS=2`（同步透传 `RUST_TEST_THREADS` / `NEXTEST_TEST_THREADS` 与 `codegen-units = 32`），避免超出 6 核 / 8 GB WSL2 限额引发报错、swap 抖动或发热降频。
- **定向优先**：日常开发与单包修复只运行目标子包测试与检查，全部通过后再执行跨包或全仓门禁。

## 门禁命令、覆盖率水线与统一锁步同版本发版核对

| 验证类别 | 标准命令 / 门禁要求 |
| --- | --- |
| 格式与 Lint | `cargo fmt -p <pkg> -- --check`、`cargo clippy -p <pkg> --all-targets --no-default-features/--all-features -- -D warnings` |
| API 文档 | `RUSTDOCFLAGS="-D warnings" cargo doc -p <pkg> --all-features --no-deps` |
| 依赖 DAG 门禁 | `cargo xtask check-deps --verbose`（单次 `cargo metadata`，0 违规） |
| 文档示例编译 | `cargo xtask check-docs`（单临时 Workspace 按 feature 签名分组隔离检查，支持 `compile_fail` 负向断言） |
| 覆盖率水线 | `cargo llvm-cov -p <pkg> --all-features --summary-only`：**L0/L1 行覆盖率 ≥ 90%**，**L2/L3 行覆盖率 ≥ 82%** |
| 性能基准 | 性能优化改动须在隔离环境下提供 `criterion` 前后对比数据，确保显著胜过噪声且常规路径无回退 |
| 统一锁步同版本发版 | 18 个发布包统一 `version.workspace = true`，同步更新根 `[workspace.package].version` 与 `[workspace.dependencies]` 中 17 个内部子包标准 SemVer 版本（不用 `=` 死锁）；核验 `cargo +1.95 check`、`cargo deny check`、18 包 `cargo package --list` 与 `cargo publish --workspace --dry-run`（详见 [develop](../../../../docs/develop.md)） |

交付结果必须如实区分：通过、预期负向失败与环境阻塞；局部测试或跳过 live 均不得表述为完整全仓验收。
