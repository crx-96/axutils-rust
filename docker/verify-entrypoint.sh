#!/usr/bin/env bash
# axutils Docker 验证容器入口脚本
# 默认以只读源码挂载 (/src) 增量同步到容器工作区 (/work)，隔离宿主机 target/ 与文件属主，
# 并封装与 docs/develop.md 和 .github/workflows/ci.yml 对齐的常用验证命令。
set -euo pipefail

SRC_DIR="${AXUTILS_SRC_DIR:-/src}"
WORK_DIR="${AXUTILS_WORK_DIR:-/work}"
TEST_THREADS="${AXUTILS_TEST_THREADS:-4}"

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
    log "预取根包依赖 (cargo fetch)"
    cargo fetch
}

fetch_matrix_deps() {
    fetch_root_deps
    log "预取下游 fixture 依赖 (http_compression, config/arbitrary_precision)"
    cargo fetch --manifest-path tests/fixtures/http_compression/Cargo.toml
    cargo fetch --manifest-path tests/fixtures/config/arbitrary_precision/Cargo.toml
}

cmd_env() {
    log "容器工具链与原生构建工具版本"
    rustc --version
    cargo --version
    rustfmt --version
    cargo clippy --version
    for tool in gcc g++ clang cmake nasm perl pkg-config rsync git python3; do
        if command -v "$tool" >/dev/null 2>&1; then
            printf '%-12s %s\n' "$tool:" "$("$tool" --version 2>&1 | awk 'NF { print; exit }')"
        else
            printf '%-12s MISSING\n' "$tool:"
        fi
    done
}

cmd_quick() {
    sync_workspace
    log "快速检查: rustfmt"
    cargo fmt --all -- --check
    log "快速检查: check --lib --no-default-features"
    cargo check --lib --no-default-features
    log "快速检查: test --no-default-features"
    cargo test --no-default-features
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
    log "Clippy: 无默认 feature 所有目标"
    cargo clippy --no-default-features --all-targets -- -D warnings
    log "Clippy: 全部 feature 所有目标"
    cargo clippy --all-features --all-targets -- -D warnings
}

cmd_quality() {
    sync_workspace
    log "Quality: 格式检查"
    cargo fmt --all -- --check
    log "Quality: Clippy (no-default-features)"
    cargo clippy --no-default-features --all-targets -- -D warnings
    log "Quality: Clippy (all-features)"
    cargo clippy --all-features --all-targets -- -D warnings
}

cmd_test() {
    sync_workspace
    fetch_root_deps
    log "Tests: 检查无默认 feature 的 library"
    cargo check --lib --no-default-features
    log "Tests: 测试无默认 feature"
    cargo test --no-default-features --no-fail-fast -- --test-threads="$TEST_THREADS"
    log "Tests: 测试全部 feature (单元、集成、Rustdoc)"
    cargo test --all-features --no-fail-fast -- --test-threads="$TEST_THREADS"
}

cmd_matrix() {
    local filter="${1:-}"
    sync_workspace
    fetch_matrix_deps
    log "Feature Matrix: 结构测试"
    cargo test --no-default-features --test feature_matrix
    if [[ -n "$filter" ]]; then
        log "Feature Matrix: 运行指定 ignored 用例 ($filter)"
        cargo test --no-default-features --test feature_matrix "$filter" -- --ignored --test-threads=1 --nocapture
    else
        log "Feature Matrix: 完整 ignored 矩阵"
        cargo test --no-default-features --test feature_matrix -- --ignored --test-threads=1 --nocapture
    fi
}

cmd_docs_examples() {
    local filter="${1:-${AXUTILS_DOCS_EXAMPLE_FILTER:-}}"
    sync_workspace
    fetch_root_deps
    log "Docs Examples: 元数据与结构检查"
    cargo test --no-default-features --test docs_examples
    if [[ -n "$filter" ]]; then
        log "Docs Examples: 按过滤条件编译示例 ($filter)"
        AXUTILS_DOCS_EXAMPLE_FILTER="$filter" \
            cargo test --no-default-features --test docs_examples -- --ignored --test-threads=1 --nocapture
    else
        log "Docs Examples: 编译全部 Markdown 示例"
        cargo test --no-default-features --test docs_examples -- --ignored --test-threads=1 --nocapture
    fi
}

cmd_docs() {
    sync_workspace
    fetch_root_deps
    log "Docs: 构建无默认 feature 的 API 文档"
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --no-default-features
    log "Docs: 构建全部 feature 的 API 文档"
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
    log "Docs: 检查 Markdown 示例元数据"
    cargo test --no-default-features --test docs_examples
    log "Docs: 编译全部 Markdown 示例"
    cargo test --no-default-features --test docs_examples -- --ignored --test-threads=1 --nocapture
    log "Docs: 验证 library 本地发布包 (--all-features --allow-dirty)"
    cargo package --all-features --allow-dirty
}

cmd_rustdoc_lint() {
    sync_workspace
    log "Rustdoc Lint: 无默认 feature (-D warnings -W missing_docs)"
    cargo rustdoc --no-default-features --lib -- -D warnings -W missing_docs
    log "Rustdoc Lint: 全部 feature (-D warnings -W missing_docs)"
    cargo rustdoc --all-features --lib -- -D warnings -W missing_docs
    log "Rustdoc Lint: 运行全部 feature Rustdoc 测试"
    cargo test --doc --all-features -- --test-threads="$TEST_THREADS"
}

cmd_package() {
    sync_workspace
    log "Package: 列出发布包文件清单"
    cargo package --list --allow-dirty
    log "Package: 构建全部 feature 本地包"
    cargo package --all-features --allow-dirty
    log "Package: 发布前 dry-run 检查"
    cargo publish --dry-run --allow-dirty
    run_git_diff_check
}

cmd_ci() {
    sync_workspace
    fetch_matrix_deps
    log "CI [1/4]: Format and Clippy"
    cargo fmt --all -- --check
    cargo clippy --no-default-features --all-targets -- -D warnings
    cargo clippy --all-features --all-targets -- -D warnings

    log "CI [2/4]: Tests (no-default-features + all-features)"
    cargo check --lib --no-default-features
    cargo test --no-default-features --no-fail-fast -- --test-threads="$TEST_THREADS"
    cargo test --all-features --no-fail-fast -- --test-threads="$TEST_THREADS"

    log "CI [3/4]: Feature and API matrix"
    cargo test --no-default-features --test feature_matrix
    cargo test --no-default-features --test feature_matrix -- --ignored --test-threads=1 --nocapture

    log "CI [4/4]: Documentation and package"
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --no-default-features
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
    cargo test --no-default-features --test docs_examples
    cargo test --no-default-features --test docs_examples -- --ignored --test-threads=1 --nocapture
    cargo package --all-features --allow-dirty
    run_git_diff_check
}

cmd_cargo() {
    if [[ $# -eq 0 ]]; then
        die "cargo 子命令缺少参数，例如: cargo test --no-default-features --features http --test http"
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
  quick                      快速检查 (fmt/check/test/clippy/tree/git diff --check)
  fmt                        格式检查 (cargo fmt --all -- --check)
  fmt-fix                    原地格式化宿主机源码 (cargo fmt --all)
  clippy                     无默认与全 feature 的全目标 Clippy 检查
  quality                    对齐 CI Format and Clippy (fmt + clippy)
  test                       对齐 CI Tests (无默认与全 feature 的单元、集成和 Rustdoc 测试)
  matrix [CASE_FILTER]       对齐 CI Feature and API matrix (可传单用例过滤名)
  docs-examples [FILTER]     检查并编译 Markdown 示例 (可传文档路径或代码块过滤)
  docs                       对齐 CI Documentation and package (rustdoc + 示例 + package)
  rustdoc-lint               规范审查补充检查 (missing_docs + Rustdoc 测试)
  package                    发布前本地打包与 publish --dry-run 检查
  ci | all                   完整本地非 live CI 流程 (quality + test + matrix + docs)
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
