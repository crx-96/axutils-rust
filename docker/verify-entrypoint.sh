#!/usr/bin/env bash
# axutils Docker 验证容器入口脚本
# 默认以只读源码挂载 (/src) 增量同步到容器工作区 (/work)，隔离宿主机 target/ 与文件属主，
# 并封装与 docs/develop.md 和 .github/workflows/ci.yml 对齐的常用验证命令。
set -euo pipefail

SRC_DIR="${AXUTILS_SRC_DIR:-/src}"
WORK_DIR="${AXUTILS_WORK_DIR:-/work}"
TEST_THREADS="${AXUTILS_TEST_THREADS:-2}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
export RUST_TEST_THREADS="${RUST_TEST_THREADS:-$TEST_THREADS}"
export NEXTEST_TEST_THREADS="${NEXTEST_TEST_THREADS:-$TEST_THREADS}"
export CARGO_PROFILE_DEV_CODEGEN_UNITS="${CARGO_PROFILE_DEV_CODEGEN_UNITS:-32}"
export CARGO_PROFILE_TEST_CODEGEN_UNITS="${CARGO_PROFILE_TEST_CODEGEN_UNITS:-32}"
if [[ "${AXUTILS_OFFLINE:-0}" == "1" ]]; then
    export CARGO_NET_OFFLINE=true
fi

log() {
    printf '\n==> %s\n' "$*"
}

die() {
    printf '错误: %s\n' "$*" >&2
    exit 1
}

# 将宿主机只读源码同步到容器工作区，排除构建产物、索引与本地凭据目录。
sync_workspace() {
    if [[ ! -d "$SRC_DIR" ]]; then
        die "未找到源码挂载目录: $SRC_DIR"
    fi
    mkdir -p "$WORK_DIR"
    rsync -a --delete \
        --exclude='/target/' \
        --exclude='/tests/**/target/' \
        --exclude='/.codegraph/' \
        --exclude='/config/' \
        --exclude='/.omo/' \
        --exclude='/Cargo.lock' \
        "$SRC_DIR/" "$WORK_DIR/"
    git config --global --add safe.directory "$WORK_DIR" >/dev/null 2>&1 || true
    git config --global --add safe.directory "$SRC_DIR" >/dev/null 2>&1 || true
    cd "$WORK_DIR"
}

run_git_diff_check() {
    if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
        log "git diff --check"
        git -c core.fileMode=false -c core.autocrlf=input diff --check
    fi
}

fetch_root_deps() {
    if [[ "${AXUTILS_OFFLINE:-0}" == "1" ]]; then
        log "离线模式 (AXUTILS_OFFLINE=1): 跳过 cargo fetch，直接复用本地缓存卷"
        return 0
    fi
    log "预取工作区依赖 (cargo fetch)"
    cargo fetch
}

fetch_matrix_deps() {
    fetch_root_deps
    if [[ "${AXUTILS_OFFLINE:-0}" == "1" ]]; then
        return 0
    fi
    log "预取下游 fixture 依赖 (http_compression, config/arbitrary_precision, scheduler_abort)"
    cargo fetch --manifest-path tests/fixtures/http_compression/Cargo.toml
    cargo fetch --manifest-path tests/fixtures/config/arbitrary_precision/Cargo.toml
    cargo fetch --manifest-path tests/fixtures/scheduler_abort/Cargo.toml
}

cmd_env() {
    log "容器工具链与原生构建工具版本"
    rustc --version
    cargo --version
    rustfmt --version
    cargo clippy --version
    for sub in nextest llvm-cov deny semver-checks; do
        if cargo "$sub" --version >/dev/null 2>&1; then
            printf '%-18s %s\n' "cargo-$sub:" "$(cargo "$sub" --version 2>&1 | awk 'NF { print; exit }')"
        else
            printf '%-18s MISSING\n' "cargo-$sub:"
        fi
    done
    if rustup component list --installed | grep -q '^llvm-tools'; then
        printf '%-18s %s\n' "llvm-tools:" "installed"
    else
        printf '%-18s MISSING\n' "llvm-tools:"
    fi
    for tool in gcc g++ clang cmake nasm perl pkg-config rsync git python3; do
        if command -v "$tool" >/dev/null 2>&1; then
            printf '%-18s %s\n' "$tool:" "$("$tool" --version 2>&1 | awk 'NF { print; exit }')"
        else
            printf '%-18s MISSING\n' "$tool:"
        fi
    done
}

cmd_quick() {
    sync_workspace
    log "快速检查: rustfmt"
    cargo fmt --all -- --check
    fetch_root_deps
    log "快速检查: 依赖 DAG 与零外部依赖门禁"
    cargo xtask check-deps
    log "快速检查: check --lib --no-default-features"
    cargo check --lib --no-default-features
    log "快速检查: test --no-default-features"
    cargo test --no-default-features -- --test-threads="$TEST_THREADS"
    log "快速检查: clippy --no-default-features"
    cargo clippy --no-default-features --all-targets -- -D warnings
    log "快速检查: 默认依赖树"
    cargo tree --no-default-features --edges normal,build
    run_git_diff_check
}

cmd_fmt() {
    sync_workspace
    log "格式检查: cargo fmt --all -- --check"
    cargo fmt --all -- --check
}

cmd_fmt_fix() {
    if [[ ! -d "$SRC_DIR" ]]; then
        die "未找到源码挂载目录: $SRC_DIR"
    fi
    if [[ ! -w "$SRC_DIR/Cargo.toml" ]]; then
        die "fmt-fix 需要读写挂载宿主机仓库，请通过包装脚本调用 fmt-fix"
    fi
    cd "$SRC_DIR"
    log "原地格式化源码: cargo fmt --all"
    cargo fmt --all
}

cmd_clippy() {
    sync_workspace
    fetch_root_deps
    log "Clippy: 无默认 feature 全工作区所有目标"
    cargo clippy --workspace --no-default-features --all-targets -- -D warnings
    log "Clippy: 全部 feature 全工作区所有目标"
    cargo clippy --workspace --all-features --all-targets -- -D warnings
}

cmd_quality() {
    sync_workspace
    log "Quality: 格式检查"
    cargo fmt --all -- --check
    fetch_root_deps
    log "Quality: Workspace 依赖 DAG 与隔离规则"
    cargo xtask check-deps --verbose
    log "Quality: Clippy (workspace, no-default-features)"
    cargo clippy --workspace --no-default-features --all-targets -- -D warnings
    log "Quality: Clippy (workspace, all-features)"
    cargo clippy --workspace --all-features --all-targets -- -D warnings
    log "Quality: 检查全部基准目标编译"
    cargo check --workspace --benches --all-features
}

cmd_test() {
    sync_workspace
    fetch_root_deps
    log "Tests: 检查无默认 feature 的全工作区 library"
    cargo check --workspace --lib --no-default-features
    log "Tests: 测试无默认 feature (全工作区)"
    cargo test --workspace --no-default-features --no-fail-fast -- --test-threads="$TEST_THREADS"
    log "Tests: 测试全部 feature (全工作区单元、集成、Rustdoc)"
    cargo test --workspace --all-features --no-fail-fast -- --test-threads="$TEST_THREADS"
}

cmd_nextest() {
    sync_workspace
    fetch_root_deps
    if [[ $# -gt 0 ]]; then
        log "Nextest (自定义参数): cargo nextest run $*"
        cargo nextest run "$@"
        return
    fi
    log "Nextest: 常规单元与集成测试 (workspace, no-default-features; 不含 doctests)"
    cargo nextest run --workspace --no-default-features --no-fail-fast -j "$TEST_THREADS"
    log "Nextest: 常规单元与集成测试 (workspace, all-features; 不含 doctests)"
    cargo nextest run --workspace --all-features --no-fail-fast -j "$TEST_THREADS"
}

cmd_coverage() {
    sync_workspace
    fetch_root_deps
    local cov_dir="${CARGO_TARGET_DIR:-target}/llvm-cov"
    mkdir -p "$cov_dir"
    log "Coverage: 清理旧覆盖率数据"
    cargo llvm-cov clean --workspace
    log "Coverage: 采集 no-default-features 全工作区覆盖率"
    cargo llvm-cov --workspace --exclude xtask --exclude axutils-testkit --no-default-features --no-report -- --test-threads="$TEST_THREADS"
    log "Coverage: 采集 all-features 全工作区覆盖率"
    cargo llvm-cov --workspace --exclude xtask --exclude axutils-testkit --all-features --no-report -- --test-threads="$TEST_THREADS"
    log "Coverage: 汇总报告 (排除 tests/ 与 benches/)"
    cargo llvm-cov report \
        --ignore-filename-regex '(^|/)(tests|benches)/' \
        --summary-only
    cargo llvm-cov report \
        --ignore-filename-regex '(^|/)(tests|benches)/' \
        --lcov \
        --output-path "$cov_dir/lcov.info"
    log "Coverage: LCOV 产物已写入 $cov_dir/lcov.info"
}

cmd_bench() {
    sync_workspace
    fetch_root_deps
    if [[ $# -gt 0 ]]; then
        log "Bench: cargo bench $*"
        cargo bench "$@"
    else
        log "Bench: 运行全部基准 (all-features)"
        cargo bench --all-features
    fi
}

# 解析当前分支祖先链上版本号最高的 v[0-9]* 发布标签作为默认 SemVer 基线（避免跨分支误选或提交图距离偏差）。
resolve_latest_baseline_rev() {
    local latest_tag=""
    IFS= read -r latest_tag < <(
        git -c versionsort.suffix=- tag --merged HEAD --list 'v[0-9]*' --sort=-v:refname 2>/dev/null
    ) || true
    printf '%s\n' "$latest_tag"
}

cmd_policy() {
    local offline="${AXUTILS_OFFLINE:-0}"
    local baseline_rev="${AXUTILS_SEMVER_BASELINE_REV:-}"
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --offline)
                offline="1"
                shift
                ;;
            --baseline-rev)
                baseline_rev="${2:?--baseline-rev 缺少参数}"
                shift 2
                ;;
            --baseline-rev=*)
                baseline_rev="${1#--baseline-rev=}"
                if [[ -z "$baseline_rev" ]]; then
                    die "--baseline-rev 缺少参数"
                fi
                shift
                ;;
            *)
                die "policy 不支持的参数: $1"
                ;;
        esac
    done

    sync_workspace
    if [[ "$offline" != "1" ]]; then
        fetch_root_deps
    fi

    if [[ -z "$baseline_rev" ]]; then
        baseline_rev="$(resolve_latest_baseline_rev)"
        if [[ -z "$baseline_rev" ]]; then
            die "未在当前分支 Git 历史中找到 v[0-9]* 发布标签，请通过 --baseline-rev <rev> 或 AXUTILS_SEMVER_BASELINE_REV 显式指定 SemVer 基线"
        fi
    fi

    if [[ "$offline" == "1" ]]; then
        log "Policy [1/2]: cargo-deny 离线检查 (bans/licenses/sources)"
        cargo deny --offline check bans licenses sources
        local advisory_dir="${CARGO_HOME:-$HOME/.cargo}/advisory-dbs"
        if [[ -d "$advisory_dir" ]] && [[ -n "$(ls -A "$advisory_dir" 2>/dev/null || true)" ]]; then
            log "Policy [1/2]: cargo-deny 离线复用本地 advisory-db 缓存"
            cargo deny --offline check advisories
        else
            printf '警告: 离线模式下未检测到本地 advisory-db 缓存 (%s)，已跳过 advisories 联网拉取（CI 联网模式强制硬阻断）。\n' "$advisory_dir" >&2
        fi
    else
        log "Policy [1/2]: cargo-deny 联网全量检查 (advisories/bans/licenses/sources)"
        cargo deny check
    fi

    local baseline_commit=""
    if ! baseline_commit="$(git rev-parse --verify "${baseline_rev}^{commit}" 2>/dev/null)"; then
        die "无法在当前 Git 历史中找到 SemVer 基线提交: ${baseline_rev}"
    fi
    log "Policy [2/2]: cargo-semver-checks (baseline=${baseline_rev} -> ${baseline_commit:0:7}, --all-features)"
    if [[ "$offline" == "1" ]]; then
        CARGO_NET_OFFLINE=true cargo semver-checks check-release --baseline-rev "$baseline_commit" --all-features
    else
        cargo semver-checks check-release --baseline-rev "$baseline_commit" --all-features
    fi
}

run_orthogonal_feature_regression() {
    log "正交最小 feature 隔离回归 (nextest)"
    cargo nextest run --profile ci -p axutils-http --no-default-features --features async,json -j "$TEST_THREADS"
    cargo nextest run --profile ci -p axutils-redis --no-default-features --features async,invalidation -j "$TEST_THREADS"
    cargo nextest run --profile ci -p axutils-sql --no-default-features --features sqlite -j "$TEST_THREADS"
    cargo nextest run --profile ci -p axutils-crypto --no-default-features --features aes,base64 -j "$TEST_THREADS"
}

cmd_matrix() {
    sync_workspace
    fetch_matrix_deps
    if [[ $# -gt 0 ]]; then
        log "Matrix [1/2]: Workspace 依赖 DAG 与正交 feature 隔离门禁 (xtask check-deps)"
        cargo xtask check-deps --verbose
        log "Matrix [2/2]: 运行指定 downstream_contracts 用例 ($*)"
        cargo test --no-default-features --test downstream_contracts -- --include-ignored --test-threads=1 --nocapture "$@"
        return
    fi
    log "Matrix [1/3]: Workspace 依赖 DAG 与正交 feature 隔离门禁 (xtask check-deps)"
    cargo xtask check-deps --verbose
    log "Matrix [2/3]: 正交最小 feature 隔离回归 (nextest)"
    run_orthogonal_feature_regression
    log "Matrix [3/3]: 下游契约测试 (downstream_contracts)"
    cargo test --no-default-features --test downstream_contracts -- --test-threads=1
    cargo test --no-default-features --test downstream_contracts -- --ignored --test-threads=1 --nocapture
}

cmd_docs_examples() {
    sync_workspace
    fetch_root_deps
    log "Docs Examples: 单临时 Workspace 隔离编译 Markdown 示例 (xtask check-docs)"
    cargo xtask check-docs "$@"
}

cmd_docs() {
    sync_workspace
    fetch_root_deps
    log "Docs: 构建无默认 feature 的工作区 API 文档 (-D warnings -W missing_docs)"
    RUSTDOCFLAGS="-D warnings -W missing_docs" cargo doc --workspace --no-deps --no-default-features
    log "Docs: 构建全部 feature 的工作区 API 文档 (-D warnings -W missing_docs)"
    RUSTDOCFLAGS="-D warnings -W missing_docs" cargo doc --workspace --no-deps --all-features
    log "Docs: 编译全部 Markdown 示例 (xtask check-docs)"
    cargo xtask check-docs
}

cmd_rustdoc_lint() {
    sync_workspace
    fetch_root_deps
    log "Rustdoc Lint: 全工作区无默认 feature (-D warnings -W missing_docs)"
    RUSTDOCFLAGS="-D warnings -W missing_docs" cargo doc --workspace --no-deps --no-default-features
    log "Rustdoc Lint: 全工作区全部 feature (-D warnings -W missing_docs)"
    RUSTDOCFLAGS="-D warnings -W missing_docs" cargo doc --workspace --no-deps --all-features
    log "Rustdoc Lint: 运行全部 feature 全工作区 Rustdoc 测试"
    cargo test --doc --workspace --all-features -- --test-threads="$TEST_THREADS"
}

cmd_package() {
    sync_workspace
    fetch_root_deps
    log "Package: 校验全部发布包打包清单与 tarball 内容 (排除 xtask 与 axutils-testkit)"
    cargo package --workspace --exclude xtask --exclude axutils-testkit --all-features --no-verify --allow-dirty
    log "Package: 全工作区发布前 dry-run 检查"
    cargo publish --workspace --dry-run --allow-dirty
    run_git_diff_check
}

cmd_ci() {
    sync_workspace
    fetch_matrix_deps
    log "CI [1/5]: Format, Dep Graph and Clippy"
    cargo fmt --all -- --check
    cargo xtask check-deps --verbose
    cargo clippy --workspace --no-default-features --all-targets -- -D warnings
    cargo clippy --workspace --all-features --all-targets -- -D warnings
    cargo check --workspace --benches --all-features

    log "CI [2/5]: Tests (workspace nextest + doctests)"
    cargo check --workspace --lib --no-default-features
    cargo nextest run --profile ci --workspace --no-default-features --no-fail-fast -j "$TEST_THREADS"
    cargo nextest run --profile ci --workspace --all-features --no-fail-fast -j "$TEST_THREADS"
    cargo test --doc --workspace --all-features --no-fail-fast -- --test-threads="$TEST_THREADS"

    log "CI [3/5]: Orthogonal feature isolation and downstream contracts"
    run_orthogonal_feature_regression
    cargo test --no-default-features --test downstream_contracts -- --test-threads=1
    cargo test --no-default-features --test downstream_contracts -- --ignored --test-threads=1 --nocapture

    log "CI [4/5]: Documentation and Markdown examples"
    RUSTDOCFLAGS="-D warnings -W missing_docs" cargo doc --workspace --no-deps --no-default-features
    RUSTDOCFLAGS="-D warnings -W missing_docs" cargo doc --workspace --no-deps --all-features
    cargo xtask check-docs

    log "CI [5/5]: Package verification"
    cargo package --workspace --exclude xtask --exclude axutils-testkit --all-features --no-verify --allow-dirty
    run_git_diff_check
}

cmd_cargo() {
    if [[ $# -eq 0 ]]; then
        die "cargo 子命令缺少参数，例如: cargo test -p axutils-http --all-features"
    fi
    sync_workspace
    log "执行自定义 cargo 命令: cargo $*"
    cargo "$@"
}

cmd_shell() {
    sync_workspace
    exec bash
}

cmd_help() {
    cat <<'EOF'
可用容器验证命令:
  env                        显示容器内 Rust 工具链及原生构建工具版本
  quick                      快速检查 (fmt/xtask check-deps/check/test/clippy/tree/git diff --check)
  fmt                        格式检查 (cargo fmt --all -- --check)
  fmt-fix                    原地格式化宿主机源码 (cargo fmt --all)
  clippy                     无默认与全 feature 的全工作区 Clippy 检查
  quality                    对齐 CI Format, Dep Graph and Clippy (fmt + check-deps + clippy + benches)
  test                       对齐 CI Tests (全工作区无默认与全 feature 单元、集成和 Rustdoc 测试)
  nextest [ARGS...]          用 cargo-nextest 运行全工作区单元/集成测试 (不含 doctests)
  coverage                   用 cargo-llvm-cov 采集全工作区覆盖率汇总并输出 LCOV (排除 xtask/testkit/tests/benches)
  bench [ARGS...]            运行 criterion 基准 (默认 --all-features，可传 --all-features --bench http 等)
  policy [--offline]         运行 cargo-deny 与 cargo-semver-checks (默认最新 v* 标签，支持 --baseline-rev <rev> 或 AXUTILS_SEMVER_BASELINE_REV)
  matrix [CASE_FILTER]       运行 xtask check-deps、正交最小 feature 回归与 downstream_contracts
  docs-examples [--dir PATH] 运行 cargo xtask check-docs 隔离编译 Markdown 示例
  docs                       对齐 CI Documentation (全工作区 rustdoc + xtask check-docs)
  rustdoc-lint               规范审查补充检查 (全工作区 missing_docs + Rustdoc 测试)
  package                    发布前全工作区打包核验与 publish --workspace --dry-run
  ci | all                   完整本地非 live CI 流程 (quality + test + matrix + docs + package)
  cargo <ARGS...>            在容器环境中直接执行任意 cargo 命令
  shell                      同步工作区并进入容器交互式 bash
EOF
}

COMMAND="${1:-help}"
if [[ $# -gt 0 ]]; then
    shift
fi

case "$COMMAND" in
    env) cmd_env "$@" ;;
    quick) cmd_quick "$@" ;;
    fmt) cmd_fmt "$@" ;;
    fmt-fix) cmd_fmt_fix "$@" ;;
    clippy) cmd_clippy "$@" ;;
    quality) cmd_quality "$@" ;;
    test) cmd_test "$@" ;;
    nextest) cmd_nextest "$@" ;;
    coverage) cmd_coverage "$@" ;;
    bench) cmd_bench "$@" ;;
    policy) cmd_policy "$@" ;;
    matrix|feature-matrix) cmd_matrix "$@" ;;
    docs-examples) cmd_docs_examples "$@" ;;
    docs) cmd_docs "$@" ;;
    rustdoc-lint) cmd_rustdoc_lint "$@" ;;
    package) cmd_package "$@" ;;
    ci|all) cmd_ci "$@" ;;
    cargo) cmd_cargo "$@" ;;
    shell) cmd_shell "$@" ;;
    help|-h|--help) cmd_help ;;
    *)
        die "未知命令: $COMMAND (运行 help 查看可用命令)"
        ;;
esac
