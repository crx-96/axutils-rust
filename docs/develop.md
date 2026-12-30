# 开发、测试与验收指南

本文档汇总 `axutils` 4.0 工作区的宿主机防卡顿配置、定向与全仓验收命令、离线替身与受控 live 测试编排、覆盖率水线及统一同版本发布核验流程。

---

## 一、宿主机防卡顿三件套（16C/22T、32 GB 基线）

为避免 20 成员工作区并行构建或重负载测试打满 CPU / 内存 / 磁盘 I/O，仓库已内置三处限流配置：

1. **`.cargo/config.toml`**：固定 `[build] jobs = 12` 与 `xtask = "run --package xtask --"` 别名（不硬编码链接器路径，保持跨平台可移植；Windows/Linux 本机若已安装 `lld`/`rust-lld`，可在用户个人 `~/.cargo/config.toml` 按需配置加速链接）。
2. **根 `Cargo.toml` Profile 优化**：`[profile.dev]` 与 `[profile.test]` 统一设置 `debug = "line-tables-only"`，同时已内置 `[profile.dev.package."*"] debug = false` 与 `[profile.test.package."*"] debug = false`，既大幅降低调试符号体积与链接耗时，又根治 Windows 含非 ASCII 路径下 MSVC 处理第三方依赖 PDB 报错 `D8050` 的问题。
3. **`.config/nextest.toml` 分组限流**：全局固定 `test-threads = 10`，并按测试资源特征分槽位预扣：
   - `cargo-subprocess`（`max-threads = 6`, `threads-required = 6`）：约束 `downstream_contracts` 等内嵌子 `cargo` 测试（子 `cargo` 统一传 `-j 6 --offline`）；
   - `heavy-fs-io`（`max-threads = 4`）：`axutils-fs`、`axutils-config`、`axutils-log`；
   - `timing-and-net`（`max-threads = 4`）：`axutils-scheduler`、`axutils-http`、`axutils-email`、`axutils-axum`、`axutils-rt`；
   - `docker-live`（`max-threads = 2`）：显式触发的外部服务 live 测试。

---

## 二、日常定向验证命令

局部修改优先定向验证受影响子包，通过后再执行跨包门禁：

```powershell
# 1. 格式检查
cargo fmt -p <pkg> -- --check

# 2. 最小与全特性测试（含 doctest；若已安装 nextest 可用 cargo nextest run -p <pkg>）
cargo test -p <pkg> --no-default-features --offline
cargo test -p <pkg> --all-features --offline

# 3. 零警告 Clippy 与 Rustdoc
cargo clippy -p <pkg> --all-targets --no-default-features --offline -- -D warnings
cargo clippy -p <pkg> --all-targets --all-features --offline -- -D warnings
$env:RUSTDOCFLAGS = "-D warnings"; cargo doc -p <pkg> --all-features --no-deps --offline

# 4. 依赖树核验（确认默认零第三方依赖与正交 feature 隔离）
cargo tree -p <pkg> --no-default-features --edges normal --offline
```

---

## 三、`cargo xtask` 工作区门禁

```powershell
# 1. 四层单向 DAG、默认零第三方依赖与已退役依赖禁令（基于单次 cargo metadata）
cargo xtask check-deps --verbose

# 2. Markdown 示例隔离编译检查（按 feature 签名分组，支持 compile_fail 负向断言）
cargo xtask check-docs

# 3. 受控外部服务测试栈编排（仅启停本次 docker/compose.services.yml 容器）
cargo xtask live-env status
cargo xtask live-env up
cargo xtask live-env down
```

> **共享 Docker 守护进程安全红线**：`cargo xtask live-env` 仅操作带隔离项目名的本次测试容器（配置 `tmpfs` 与资源限额），**严禁**退出 Docker Desktop、杀死守护进程或执行 `wsl --shutdown`。真实凭据仅允许存放在被 `.gitignore` 忽略的 `config/` 目录。

---

## 四、离线协议替身与覆盖率水线

- **离线测试基座 (`axutils-testkit`)**：HTTP、Redis（含多端口 Cluster `MOVED`/`ASK` 重定向）、SMTP（含 TLS/STARTTLS 与峰值并发连接统计）及 SQL（PostgreSQL/MySQL `SQLSTATE` Wire 桩）均可在完全离线、无 Docker 环境下完成高保真端到端验证。
- **单集成测试收敛**：每个发布子包最多保留 1 个 `tests/it.rs`，依靠 `GlobalCell::with_scoped` 实现同进程零串味隔离。
- **行覆盖率水线（`cargo-llvm-cov`）**：
  - **L0 / L1 子包 ≥ 90%**
  - **L2 / L3 子包 ≥ 82%**

```powershell
cargo llvm-cov -p <pkg> --all-features --summary-only --offline
```

---

## 五、统一同版本发布与合规核验流程

### 5.1 统一锁步同版本（Lockstep）策略

- 全工作区 **18 个发布包**（17 个 L0–L3 业务子包 + L4 根门面 `axutils`）全部通过 `version.workspace = true` 共享根 `Cargo.toml` 的 `[workspace.package].version`；`axutils-testkit` 与 `xtask` 标注 `publish = false`，永远不对外发布。
- 每次升版本时，同步更新根 `Cargo.toml` 中的：
  1. `[workspace.package].version`（如 `"4.0.1"`）；
  2. `[workspace.dependencies]` 下全部 17 个内部发布子包的 `version` 字段，采用标准 SemVer 兼容声明（如 `version = "4.0.1"`），**严禁使用 `=4.0.1` 死锁**，避免下游同时引入多个子包或传递依赖时触发版本求解冲突。
- 同步在 [CHANGELOG.md](../CHANGELOG.md) 归档目标版本变更记录，并确认 `git status` 工作树干净、不提交根 `Cargo.lock`。

### 5.2 发布前全量门禁

```powershell
# 1. 格式、DAG 依赖门禁与文档示例隔离编译
cargo fmt --all -- --check
cargo xtask check-deps --verbose
cargo xtask check-docs

# 2. 全工作区最小特性、全特性测试与文档测试（含 MSRV 1.95 校验）
cargo test --workspace --no-default-features --offline
cargo test --workspace --all-features --offline
cargo test --workspace --doc --all-features --offline
cargo clippy --workspace --all-targets --no-default-features --offline -- -D warnings
cargo clippy --workspace --all-targets --all-features --offline -- -D warnings
cargo +1.95 check --workspace --all-features --offline

# 3. 依赖许可与安全审计（deny.toml）
cargo deny check

# 4. 18 个发布包的 package.include 白名单逐一核验（确认无源码外多余开发文件）
foreach ($pkg in @(
  'axutils-core','axutils-codec','axutils-text','axutils-time','axutils-crypto',
  'axutils-jwt','axutils-fs','axutils-config','axutils-log','axutils-rt',
  'axutils-scheduler','axutils-http','axutils-redis','axutils-sql','axutils-email','axutils-axum','axutils-image',
  'axutils'
)) {
  cargo package -p $pkg --list --allow-dirty
}
```

### 5.3 发布演练与正式一键发布（Rust 1.90+ / MSRV 1.95 原生支持）

> 正式发布与推送 Tag 均须获得明确人工授权；本地打包与 `--dry-run` 不等于正式发布。

```powershell
# 1. 登录 crates.io（仅首次或令牌更新时需要）
cargo login

# 2. 本地全工作区打包演练（按 L0 -> L1 -> L2 -> L3 -> L4 拓扑顺序模拟发布）
# 注：Windows 含非 ASCII 仓库路径下，独立 tarball 不继承根 Cargo.toml 的 debug = false，
# 编译 `ring` 可能触发 MSVC D8050，设置 CARGO_PROFILE_DEV_DEBUG=false 即可规避：
$env:CARGO_PROFILE_DEV_DEBUG = "false"
cargo publish --workspace --dry-run

# 3. 正式一键按四层 DAG 顺序发布全部 18 个发布包（自动跳过 publish = false 的 axutils-testkit 与 xtask）
cargo publish --workspace
```

### 5.4 已发布同版本包、首次 4.0.0 限流与 Git Tag 说明

- **已发布同版本与未改动子包行为**：原生 `cargo publish --workspace` **不会自动跳过 crates.io 已存在的同版本包**（遇到同版本已发布时会报错中断）；在统一锁步同版本策略下，每次升版本时未改动的子包也会随工作区统一发布新版本号。
- **首次注册新子包名的速率限制（HTTP 429）**：首次向 crates.io 注册大量全新 crate 名会触发新包创建速率限制导致中途失败。遇中断后无需重头再来，可按需选择：
  - 使用 `cargo publish --workspace --exclude <已发布包1> --exclude <已发布包2> ...` 跳过已成功发布的包继续按拓扑序续传；
  - 或按 `L0 -> L1 -> L2 -> L3 -> L4` 逐包执行 `cargo publish -p <pkg>` 续传；
  - 也可借助 `cargo-release` 或 `release-plz` 自动查询 crates.io 索引并跳过已发布版本。
  首次全部 18 个包注册完成后，后续版本升级（如 `4.0.1`、`4.1.0`）直接运行一次 `cargo publish --workspace` 即可完成全仓发布。
- **单一 Git Tag**：18 个发布包全部成功上线 crates.io 后，在获授权的前提下打单一工作区 Tag 并推送：
  ```powershell
  git tag -a v4.0.0 -m "Release axutils 4.0.0"
  git push origin v4.0.0
  ```

### 5.5 性能基准与容器化 CI 验证

```powershell
# 隔离环境下按域运行 criterion 基准
cargo bench --bench core_text
cargo bench --bench crypto_jwt
```

仓库亦提供与 Linux CI 环境一致的容器化验证脚本 `./scripts/docker-verify.ps1`（Windows）与 `./scripts/docker-verify.sh`（Linux/macOS），默认受 `--cpus=12 --memory=16g` 限流。
