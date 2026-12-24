# axutils 开发与验收

本文档维护开发命令和验证范围选择。公共模块与 feature 契约见
[模块与 feature 定位](module-map.md)。

下面按验证目的分组，可按改动影响组合使用，不需要逐级执行。选择能检验原问题、受影响契约
和主要失败路径的检查；复杂或高风险变化增加相应证据，局部变化优先复用现有测试。
已有结果与当前代码、feature 和环境一致时可复用；新改动、失败或未解决疑点再触发补充验证。

规范入口见 [AGENTS.md](../AGENTS.md)，库级判断依据见
[Rust library 审查 Skill](skills/review-rust-library-change/SKILL.md)。以下命令提供不同范围的证据，
不替代对公共契约和实际行为的审查。

## 环境

- MSRV、edition 和默认 feature：以 [Cargo.toml](../Cargo.toml) 为准。
- 工作目录：仓库根目录

确认环境：

```bash
rustc --version
cargo --version
```

普通验证复用现有构建缓存。测量冷缓存或隔离并发任务时可设置独立 `CARGO_TARGET_DIR`；清理范围
限于本任务创建且已无用途的目录，保留用户进程和其他任务的有效缓存。

Windows 受限执行环境可能分别限制系统临时目录的重命名及 loopback socket。遇到
`PermissionDenied` 时先用原失败用例区分环境与实现：必要时仅为测试子进程设置 `TEMP`/`TMP`
到仓库 `target/` 下独立的任务临时目录，或按工具权限流程运行本机网络 fixture。不要修改全局
环境、关闭断言或增加超时来掩盖权限限制；验证完成后只清理本任务创建且不再使用的临时材料。

## Docker 隔离验证（推荐）

Windows 或精简本机环境若缺少 `cmake`、`nasm`、`clang`、`perl` 等原生构建依赖，编译
`aws-lc-sys` 等 `-sys` crate 时可能出现本机报错但 GitHub Actions Linux CI 通过的差异。
仓库提供统一的 Linux 验证镜像与本地封装脚本，使常用检查、测试、矩阵和自定义 `cargo` 命令
都能在隔离容器中复现 CI 环境：

- 镜像定义：[docker/verify.Dockerfile](../docker/verify.Dockerfile) 与
  [docker/verify-entrypoint.sh](../docker/verify-entrypoint.sh)
- 封装入口：Windows PowerShell 使用 [scripts/docker-verify.ps1](../scripts/docker-verify.ps1)，
  Linux/macOS/Git Bash 使用 [scripts/docker-verify.sh](../scripts/docker-verify.sh)
- 隔离与缓存：除 `fmt-fix` 外一律以只读方式挂载宿主机仓库，并增量同步至容器工作区
  （自动排除 `target/`、`.codegraph/`、`config/`、`Cargo.lock`）；Cargo 下载缓存与编译产物
  保存在带 `managed-by=axutils-docker-verify` 标签的独立 Docker 命名卷中，二次运行复用增量缓存，
  不会污染宿主机 `target/` 或读取本地 `config/` 凭据。

常用封装命令（PowerShell 示例；Bash 下替换为 `./scripts/docker-verify.sh`）：

```powershell
# 查看容器工具链与原生构建工具
.\scripts\docker-verify.ps1 env

# 快速检查（fmt / check / test / clippy / tree / git diff --check）
.\scripts\docker-verify.ps1 quick

# 对齐 CI 的四个独立任务
.\scripts\docker-verify.ps1 quality          # Format and Clippy
.\scripts\docker-verify.ps1 test             # 无默认与全部 feature 的单元、集成和 Rustdoc 测试
.\scripts\docker-verify.ps1 test-msrv        # 自动读取 Cargo.toml 的 MSRV 镜像执行 test
.\scripts\docker-verify.ps1 matrix           # Feature and API matrix（含依赖预取与完整 ignored）
.\scripts\docker-verify.ps1 docs             # API 文档、Markdown 示例编译与本地 package 检查

# 完整非 live CI 验证（依次执行 quality + test + matrix + docs）
.\scripts\docker-verify.ps1 ci

# 局部矩阵、单文档示例、规范补充检查、基准、覆盖率、合规门禁与发布前检查
.\scripts\docker-verify.ps1 matrix common_capability_matrix
.\scripts\docker-verify.ps1 docs-examples docs/examples/http.md
.\scripts\docker-verify.ps1 nextest
.\scripts\docker-verify.ps1 coverage
.\scripts\docker-verify.ps1 bench --all-features --bench core_text
.\scripts\docker-verify.ps1 policy
.\scripts\docker-verify.ps1 policy --offline
.\scripts\docker-verify.ps1 rustdoc-lint
.\scripts\docker-verify.ps1 package

# 使用容器 rustfmt 原地格式化宿主机代码
.\scripts\docker-verify.ps1 fmt-fix

# 透传任意 cargo 命令（适用于下文所有领域验证命令）
.\scripts\docker-verify.ps1 cargo test --no-default-features --features http --test http --test http_tls --test http_global
.\scripts\docker-verify.ps1 cargo test --no-default-features --features sqlx-sqlite --test sqlx

# 仅清理本脚本创建的缓存卷（不影响其他 Docker 容器与卷）
.\scripts\docker-verify.ps1 clean-cache
```

可选前置参数：`-Toolchain stable|msrv`、`-RustImage <image>`、`-Rebuild`（重建镜像）、
`-Isolated`（不复用 work 卷，使用一次性容器临时目录）、`-Jobs <N>`、`-TestThreads <N>`。
默认使用 Docker 自身网络配置，不注入宿主机代理环境变量；PowerShell 中直接透传包含 `--` 的
`cargo` 参数时，为避免 pwsh 吞掉第一个 `--`，可写成 `'--'` 或优先使用 `matrix` / `docs-examples`
等内置子命令。

## GitHub Actions CI

[CI 工作流](../.github/workflows/ci.yml) 在 push、pull request 和手动触发时运行；同一 PR 或分支有
新提交时取消旧验证。各任务独立报告结果，测试矩阵中的一个平台失败不会取消其他平台。

| 任务 | 环境与范围 |
| --- | --- |
| Format and Clippy | Linux / stable；格式检查，无默认及全部 feature 的所有目标 Clippy（`-D warnings`），以及 `cargo check --benches --all-features` |
| Tests | Linux、Windows / stable，以及 Linux / MSRV；无默认及全部 feature 的单元、集成和 Rustdoc 测试（`TEST_THREADS` 与 `CARGO_BUILD_JOBS` 解耦；stable Linux 额外运行 `http`/`sqlx-sqlite`/`redis-invalidation` 最小单域回归） |
| Feature matrix (`shard-1`..`shard-3`) | Linux / stable；根 manifest 全 feature 完整性结构测试 + 17 个共享缓存组拆分为 3 个并行 shard（各 shard 独立缓存 key） |
| Feature matrix (isolated removed-provider) | Linux / stable；独立调度第 18 组 `semantic_removed_provider_feature_matrix`（独立 `TemporaryTarget`，不混入共享缓存） |
| Documentation | Linux / stable；两种 feature 集的 API 文档（`-D warnings -W missing_docs`）、Markdown 元数据及全部示例编译 |
| Package verification | Linux / stable；独立并行验证 `cargo package --all-features` 本地发布包 |
| Coverage | Linux / stable；`cargo-llvm-cov` 输出无默认与全 feature 覆盖率基线与趋势摘要及 LCOV（首轮不设强制水线） |
| Policy | Linux / stable；`cargo-deny` 依赖合规/安全检查与 `cargo-semver-checks --baseline-rev 44f9ca8 --all-features` 公共 API 兼容门禁 |

MSRV 自动读取 manifest 的 `package.rust-version`，不在工作流另存版本号。工作流复用 Cargo
依赖和构建缓存；根 `Cargo.lock` 继续保持不提交，CI 在干净检出中按 manifest 解析依赖，不使用
要求预先存在锁文件的 `--locked`。更新依赖或 Rust stable 后出现失败，应按实际诊断处理。

Feature matrix 和 Markdown runner 会在临时 crate 中执行 `cargo --offline`，因此 CI 先执行
`cargo fetch`，并按 HTTP 压缩、Config/JWT 及 `scheduler_abort` 三个下游 fixture 的 manifest 预取额外依赖。全量 ignored 仅针对
`feature_matrix` 和 `docs_examples` 两个测试目标，不开启 SMTP、Redis 单机或 Cluster 的 live
用例，也不需要 `config/` 或服务凭据。Markdown 编译通过的含义仍见下方 harness 说明。

工作流只授予仓库读取权限，Action 固定到完整 commit SHA；更新 Action 时核对上游版本、对应
SHA 和输入参数。`cargo package` 只检查本地产物，工作流不包含发布步骤。

本地复现使用下文相应命令；工作区有未提交修改时，本地打包可加 `--allow-dirty`。GitHub 的
首次实际运行仍需将工作流提交并推送；若要强制合并前通过检查，需要另行在仓库规则中将所需
检查设为必需项。

## 快速检查

适用于默认能力、可执行文档示例变化或提交前快速反馈。纯规则、措辞和格式维护通常检查文档结构、
链接及 `git diff --check` 即可；涉及库契约判断时结合项目审查 Skill 的对应主题选择验证范围。

```bash
cargo fmt --all -- --check
cargo check --lib --no-default-features
cargo test --no-default-features
cargo clippy --no-default-features --all-targets -- -D warnings
git diff --check
```

默认依赖树应只包含本 crate：

```bash
cargo tree --no-default-features --edges normal,build
```

断言与负向用例的维护依据见 [实施与迁移](skills/review-rust-library-change/references/api-and-features.md#实施与迁移)，
检查失败时先查明契约与实现的差异。

## 领域验证

改动一个领域时，按影响选择最小语义 feature、相关组合和直接集成测试。下面是各领域可用命令，
选用与改动有关的部分；局部用例不足以证明行为或隔离关系时再扩大。

### FS 与 Config

```bash
cargo check --no-default-features --features fs-async
cargo check --no-default-features --features fs-temp
cargo test --no-default-features --features fs-temp-async --test fs
cargo test --no-default-features --features fs-async,fs-temp,fs-temp-async --test fs

cargo check --no-default-features --features config
cargo check --no-default-features --features config-yaml
cargo check --no-default-features --features config-toml
cargo check --no-default-features --features config-ini
cargo test --no-default-features --features config-async,config-yaml,config-toml,config-ini --test config
cargo fetch --manifest-path tests/fixtures/config/arbitrary_precision/Cargo.toml
cargo test --no-default-features --test feature_matrix config_and_jwt_downstream_arbitrary_precision_contract -- --ignored
```

### HTTP

```bash
cargo test --no-default-features --features http --test http --test http_tls --test http_global
cargo test --no-default-features --features http-json --test http_serde
cargo test --no-default-features --features http-async,http-json --test http --test http_serde
cargo tree --no-default-features --features http --edges normal,build
cargo tree --no-default-features --features http-async --edges normal,build
```

依赖树预期：同步 `http` 不含 `reqwest`，`http-async` 包含它。

下游压缩 feature 合并的行为回归使用独立 fixture，分别验证未启用压缩和启用所有 provider 压缩
feature 的组合；仅访问测试自身启动的 loopback server。首次运行需准备 fixture 的依赖缓存：

```bash
cargo fetch --manifest-path tests/fixtures/http_compression/Cargo.toml
cargo test --no-default-features --test feature_matrix http_downstream_compression_contract -- --ignored --test-threads=1 --nocapture
```

同步入口验证 ureq 的下游解压边界；异步入口验证原始字节与编码 Header 保持不变。该用例也纳入
完整 ignored 矩阵。

### Redis

```bash
cargo test --no-default-features --features redis --test redis --test redis_global
cargo test --no-default-features --features redis-cluster --test redis_cluster --test redis_global_cluster
cargo test --no-default-features --features redis-async --test redis_global_async
cargo test --no-default-features --features redis-cluster-async --test redis_global_cluster_async
cargo test --no-default-features --features redis-invalidation --lib redis::invalidation
cargo test --no-default-features --features redis-invalidation --test redis
cargo test --no-default-features --features redis-invalidation,tracing --test log_observability
cargo test --no-default-features --test feature_matrix semantic_redis_invalidation_matrix -- --ignored --test-threads=1 --nocapture
```

原 `redis_serde` 用例已并入 `--test redis`（子模块 `serde_cases::`）；上述命令不会执行 ignored 的真实服务测试。

失效队列的单元和本地 RESP 集成测试覆盖去重、容量与在途请求、数量/字节分批、超时与有限重试、再次入队、worker
唤醒/退出、立即失败时的调度让出和拥有者释放；专用 feature 矩阵覆盖单 feature、`tracing`/异步 Cluster
组合，以及只启用 `redis-async`、`redis + tokio`、`redis-async + tokio` 时不能导入队列的负向契约，并检查默认正常依赖
仍为空。Redis Markdown 示例按下方 harness 的 `docs/examples/redis.md` 过滤方式编译。

### SQLx、Scheduler 与 Axum

```bash
cargo check --no-default-features --features sqlx
cargo check --no-default-features --features sqlx-postgres
cargo check --no-default-features --features sqlx-mysql
cargo test --no-default-features --features sqlx-postgres --test sqlx
cargo test --no-default-features --features sqlx-mysql --test sqlx
cargo test --no-default-features --features sqlx-sqlite --test sqlx

cargo test --no-default-features --features scheduler --test scheduler --test scheduler_global
cargo test --no-default-features --test feature_matrix scheduler_abort_runtime_contract -- --ignored
cargo test --no-default-features --features axum --test axum
cargo test --no-default-features --features axum-tower --test axum
cargo test --no-default-features --features axum-tower-http --test axum
cargo test --no-default-features --features axum-governor --test axum
```

`axum`、`scheduler` 与 `jwt` 已试点配置单 gate `[[test]] required-features`：全量 `--no-default-features`
会自动跳过这三个 target，单独执行 `--no-default-features --test <name>` 时须显式开启对应 `--features <name>`，
否则 Cargo 会直接提示缺少必需 feature。依赖树预期：SQLx 单 driver 与另外两个 driver 隔离；`scheduler` 单 feature 提供完整调度 API。
SQLx 错误分类用例不连接数据库；SQLite 的既有 client 回归使用内存数据库。

### 核心纯计算、编码、时间、JWT、Email 与日志

```bash
# 核心零依赖与纯逻辑聚合 target（原 convert/format/tree/concurrency 已合并为 core）
cargo test --no-default-features --test core
cargo test --no-default-features --features itoa,ryu,zmij,uuid --test core --test convert_alloc
cargo test --no-default-features --features rand,regex,phone-validation,template-strfmt,template-minijinja --lib utils
cargo test --no-default-features --features chrono,time,jiff --lib time
cargo test --no-default-features --features chrono,time,jiff --test time
cargo test --no-default-features --features base64,md5,aes,encoding_rs,secure-random --lib crypto
cargo test --no-default-features --features base64,md5,aes,encoding_rs,secure-random --test crypto --test crypto_global --test crypto_aes_alloc
cargo test --no-default-features --features tokio --test core --test tokio
cargo test --no-default-features --features tokio,task-group --test tokio
cargo test --no-default-features --features jwt --test jwt --test jwt_codec --test jwt_global
cargo test --no-default-features --features email --test email_live
cargo test --no-default-features --features email-async --lib email
cargo test --no-default-features --features tracing --lib telemetry
cargo test --no-default-features --features logging --test log_global --test log_lifecycle --test log_conflict --test log_observability
```

`core` 内部通过子模块 `convert::`、`format::`、`tree::`、`concurrency::` 过滤；`email_live` 在该命令中只运行本地配置解析测试，网络用例保持 ignored。

## 完整非 live 验证

跨领域重构先在尚未修改的实现和测试上取得基线，再增加针对遗漏的回归。下面的单元、集成及
Rustdoc 测试也可合并为 `cargo test --all-features --no-fail-fast -- --test-threads=4`；它仍不执行
ignored 的 feature matrix、Markdown harness 或 live 场景，不能替代下面对应检查。

共享实现、跨模块依赖、公共路径迁移、feature 组合或发布级变化可能扩大回归面，按影响考虑本节
检查。影响广、边界难以收敛、准备发布或用户要求全量验收时，采用快速检查及本节完整集合，
覆盖 feature matrix 和 Markdown 示例。能明确限定影响的公共 API 或 feature 小改动，可先验证
相关正负 fixture、组合、依赖树与文档；证据有缺口时补充对应检查，按实际范围报告。

```bash
cargo check --all-features
cargo test --all-features --no-fail-fast -- --test-threads=4
cargo clippy --all-features --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings -W missing_docs" cargo doc --no-deps --all-features
cargo test --doc --all-features -- --test-threads=4
```

若需要分开执行单元测试与特定集成测试，请使用 `--lib` 搭配具体 `--test <target>`（避免同时串联
`--lib` 与 `--tests` 导致库内单元测试被重复执行）。构建并发由 `CARGO_BUILD_JOBS`（或 `-j`）控制，
运行期测试并发由 `--test-threads` 控制，两者可独立调优以适配宿主机内存与链接器压力。

### Nextest、覆盖率、性能基准与合规门禁

- **`cargo-nextest`**（配置见 `.config/nextest.toml`）：仅用于加速常规单元与集成测试，显式排除
  `feature_matrix` 与 `docs_examples`，不替代 `cargo test --doc`。原生 `cargo test` 始终保持可用：
  ```bash
  cargo nextest run --no-default-features --no-fail-fast
  cargo nextest run --all-features --no-fail-fast
  ```
- **`cargo-llvm-cov`**：采集 `--no-default-features` 与 `--all-features` 常规测试覆盖率并输出排除
  `tests/` 与 `benches/` 的趋势汇总与 LCOV（首轮用于建立基线与趋势观察，不设硬性水线）：
  ```bash
  .\scripts\docker-verify.ps1 coverage
  ```
- **`criterion` 性能基准**（`benches/{http,redis,crypto_jwt,core_text,runtime_io}.rs`）：按领域物理隔离，
  性能优化须在隔离环境下采集优化前后中位数与分布对比，未胜过噪声或常规路径回退时撤销改动：
  ```bash
  cargo check --benches --all-features
  cargo bench --all-features --bench core_text
  ```
- **`cargo-deny` 与 `cargo-semver-checks`**：CI 联网模式强制检查高危 advisory、许可证、来源与相对
  `44f9ca8`（`3.2.0`）的公共 API 兼容性；离线开发可用 `--offline` 跳过联网拉取 advisory DB：
  ```bash
  cargo deny check
  cargo semver-checks check-release --baseline-rev 44f9ca8 --all-features
  ```

### Feature/API/依赖矩阵

快速结构测试：

```bash
cargo test --no-default-features --test feature_matrix
```

完整 ignored 矩阵首次运行时，先准备根包和下游 fixture 依赖：

```bash
cargo fetch
cargo fetch --manifest-path tests/fixtures/http_compression/Cargo.toml
cargo fetch --manifest-path tests/fixtures/config/arbitrary_precision/Cargo.toml
cargo test --no-default-features --test feature_matrix -- --ignored --test-threads=1 --nocapture
```

Windows x64 缺少 NASM 时，可为本次测试进程设置 `AWS_LC_SYS_PREBUILT_NASM=1`，让 AWS-LC 使用其随包提供的预编译对象。

`tests/feature_matrix/` 共包含 **17 组共享缓存用例**（14 个语义组 + 3 个下游契约 fixture，共用
`CARGO_TARGET_TMPDIR/feature-matrix` 与 `tests/support/lockfile_cache.rs` 原子 `Cargo.lock` 缓存）
以及 **第 18 组独立负例** `semantic_removed_provider_feature_matrix`（使用独立 `TemporaryTarget`，在 CI 中
单独调度，不混入共享缓存 shard）。fixture 刻意保留 `edition = "2021"` 以持续验证 Rust 2021 下游消费者对
Edition 2024 `axutils` 的兼容性。每组使用私有源码副本、manifest 和锁文件，结束时清理副本，保留编译产物供后续
复用；缓存随外层 `--target-dir` 定位，运行 `cargo clean` 即可清理。

相同 feature/edge/invert 的 `cargo tree` 查询在本次运行中复用结果，并接入原子 `Cargo.lock` 缓存播种。
非 ignored 结构测试包含根 `Cargo.toml` 全 feature 完整性校验，确保每个非 default feature 均有矩阵覆盖。
负向 API 用例逐项检查编译器诊断，已移除的 provider feature 则核对 Cargo 解析错误中的完整 feature 名称。
覆盖范围包括：

- 默认正常依赖为空；
- 每个独立 feature 有对应 API；
- 默认树/准入/文本入口，以及 `secure-random`、Tokio 单任务守卫和 PostgreSQL 分类器的能力隔离；
- `tokio` 不开放其他领域异步 API；
- HTTP、Redis、SQLx、FS、Config、Axum 的分层；
- Redis 失效队列独立 feature、公开路径与 `redis-async`/`tokio` 组合隔离；
- Scheduler 单 feature；
- canonical path 正向和旧根/公开叶路径负向；
- provider-only feature 与 allocator feature 已删除；
- 日期格式化无后缀 API 已删除（保留的旧 `timestamp*` 已标记 `#[deprecated]`）。

仅验证本批通用能力的正负 API 与默认/安全随机生产依赖边界：

```bash
cargo test --no-default-features --test feature_matrix common_capability_matrix -- --ignored --test-threads=1 --nocapture
```

### Markdown 示例

枚举和 metadata 完整性：

```bash
cargo test --no-default-features --test docs_examples
```

编译全部示例：

```bash
cargo test --no-default-features --test docs_examples -- --ignored --test-threads=1 --nocapture
```

局部排查可按文档路径或代码块编号过滤。过滤条件未匹配任何代码块时，测试会报错。

```bash
AXUTILS_DOCS_EXAMPLE_FILTER=docs/examples/http.md \
  cargo test --no-default-features --test docs_examples -- --ignored --nocapture
```

PowerShell：

```powershell
$env:AXUTILS_DOCS_EXAMPLE_FILTER = "docs/examples/http.md"
cargo test --no-default-features --test docs_examples -- --ignored --nocapture
Remove-Item Env:AXUTILS_DOCS_EXAMPLE_FILTER
```

Markdown harness 用“文档默认 feature/直接依赖 + 邻接 fence override”描述示例配置。
正向代码块按“axutils feature + 完整直接依赖语义”分组，一个 scratch crate 使用多个 bin 一次
检查；组失败后才逐 bin 回退。各次运行保留独立的源码和 manifest，正向编译共用外层目标目录下的
`tmp/docs-examples` 缓存；正向 bin 名包含文档路径、代码块编号和源码的摘要，避免并行过滤时复用其他示例的产物。`compile_fail` 用例保持独立并匹配稳定诊断。新增 fence 纳入双向
枚举；未闭合 fence、未声明的活动 `cfg` 和敏感值作为 harness 失败处理。

此 harness 提供编译证据，`compiled` 不表示执行了示例。需要验证示例行为时使用 Rustdoc 或等价
调用测试，区分真实运行、`no_run` 仅编译和明确排除的配置代码块；可运行示例应实际调用核心流程。

## 发布前检查

准备发布时，在完整非 live 验证的基础上检查本地包；仅调整发布清单等元数据时，可先运行相关
清单或打包检查，再依据影响判断其余范围：

```bash
cargo package --list --allow-dirty
cargo package --all-features --allow-dirty
cargo publish --dry-run --allow-dirty
git diff --check
```

`cargo package` 构建本地包，`cargo publish --dry-run` 使用发布流程验证包并在上传前停止。工作树已提交时可省略 `--allow-dirty`。实际发布按 AGENTS 的授权边界处理。

发布包应包含：

- `Cargo.toml`
- `README.md`
- `CHANGELOG.md`
- `LICENSE`
- `src/**`
- `docs/examples/**`

开发内容留在仓库，发布白名单排除：

- `tests/**`
- `config/**`
- `docker/**`
- `scripts/**`
- `.dockerignore`
- `AGENTS.md`
- `docs/architecture.md`
- `docs/develop.md`
- `docs/module-map.md`
- `docs/rules/**`
- `docs/skills/**`
- `docs/plans/**`
- `docs/status/**`

根目录 `Cargo.lock` 的提交约定见 AGENTS。

## 规范审查的补充检查

公共 API 文档维护或项目规范审查时，可用以下命令检查缺失说明和 Rustdoc 警告，并单独运行示例：

```bash
cargo rustdoc --no-default-features --lib -- -D warnings -W missing_docs
cargo rustdoc --all-features --lib -- -D warnings -W missing_docs
cargo test --doc --all-features -- --test-threads=4
```

这是补充诊断入口，不修改 manifest 的 lint 等级。结合 Rustdoc 渲染结果检查示例是否显示核心调用，
并核对关键断言是否实际运行；编译成功、`no_run` 和运行成功分别报告。

本地已有依赖缓存时可附加 `--offline`，此时结果只证明当前已解析依赖集；缺少缓存属于环境缺口。
检查 MSRV 时核对实际 `rustc --version`，验证平台也按实际环境记录。

涉及第三方 feature 合并时，在独立下游 fixture 中同时依赖 `axutils` 和相关 provider，并额外启用
会改变行为的 provider feature。现有 `--all-features` 仅覆盖本 crate 声明的组合，不能证明所有下游
组合都已验证。真实外部访问继续遵循 Live 测试条件，本地复现优先使用 loopback 或内存 fixture。

规范审查的问题分类与证据报告方式见
[Skill 的审查与交付](skills/review-rust-library-change/SKILL.md#审查与交付)。

## 性能测量

比较 feature 或 harness 性能时对齐工具链、命令和缓存条件，区分冷构建与热构建，确保结果
具有可比性。

PowerShell 示例：

```powershell
$target = Join-Path $env:TEMP "axutils-http-sync-bench"
$elapsed = Measure-Command {
    cargo check --no-default-features --features http --target-dir $target
}
$elapsed.TotalSeconds
```

根据比较目的记录：

- 工具链和目标平台；
- feature 集；
- 冷/热缓存；
- wall-clock 时间；
- Cargo 子进程或唯一依赖树调用数；
- 是否存在并发任务。

性能目标按当前任务与可复核基线确定；提升以保留安全、边界和负向契约为前提，历史任务的降幅
作为参考，不直接用作当前验收目标。

## Live 测试

以下测试默认 ignored：

- SMTP；
- Redis 单机；
- Redis Cluster。

运行 live 场景时核对用户对此服务与操作的明确授权、受控服务、被忽略的本地配置，以及值为 `1`
的一次性 opt-in 环境变量，然后单独执行；这些条件作用于真实外部访问，普通“全量测试”使用
非 live 集合，保持 live 用例的 `#[ignore]`。敏感信息按 AGENTS 脱敏处理，缺配置或未运行时如实
记录状态，不把跳过记为成功。

## 失败处理

- 保留诊断所需的 stdout/stderr 和失败命令，并按 AGENTS 处理敏感内容；区分源码问题、fixture
  问题、资源不足与环境权限问题，依据原因选择下一步。
- feature 负向用例以目标 rustc 诊断作为预期失败证据，其他编译失败继续排查。
- 页面文件或并发 linker 资源不足时可降低测试线程或使用独立 target，保留测试集合与语义。
- 临时目录清理失败时说明遗留内容和位置，妥善处理本任务的凭据、日志或大型 target。
