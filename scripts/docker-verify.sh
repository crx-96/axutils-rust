#!/usr/bin/env bash
# 在 Docker 隔离容器中运行 axutils 的测试、检查、矩阵与自定义 cargo 命令（Linux / macOS / Git Bash）。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
DOCKERFILE_PATH="$REPO_ROOT/docker/verify.Dockerfile"
CARGO_TOML_PATH="$REPO_ROOT/Cargo.toml"

show_usage() {
    cat <<'EOF'
用法:
  ./scripts/docker-verify.sh [选项] <命令> [参数...]

前置选项:
  --toolchain <stable|msrv>  选择工具链 (默认: stable；msrv 自动读取 Cargo.toml 的 rust-version)
  --rust-image <image>       显式指定基础 Rust 镜像 (例如 rust:1.100.0-bookworm)
  --rebuild                  强制重新构建验证镜像
  --isolated                 不复用 work 缓存卷，使用一次性容器临时目录进行纯净验证
  --jobs <N>                 设置容器内 CARGO_BUILD_JOBS (默认: 4，或 AXUTILS_DOCKER_JOBS)
  --cpus <N>                 设置 docker run CPU 上限 (默认: 4，或 AXUTILS_DOCKER_CPUS)
  --memory <SIZE>            设置 docker run 内存上限 (默认: 6g，或 AXUTILS_DOCKER_MEMORY)
  --test-threads <N>         设置测试线程数 (默认: 2，或 AXUTILS_TEST_THREADS)
  -h | --help                显示帮助

常用命令:
  env                        查看容器内工具链与原生工具版本
  quick                      快速检查 (fmt / xtask check-deps / check / test / clippy / tree / git diff --check)
  fmt                        格式检查 (cargo fmt --all -- --check)
  fmt-fix                    使用容器 rustfmt 原地格式化宿主机源码
  clippy                     无默认与全部 feature 的全工作区 Clippy 检查
  quality                    对齐 CI Format, Dep Graph and Clippy
  test                       对齐 CI Tests (全工作区无默认与全部 feature)
  test-msrv                  快捷方式：以 MSRV 工具链运行 test
  nextest [ARGS...]          使用 cargo-nextest 运行全工作区单元/集成测试 (不含 doctests)
  coverage                   使用 cargo-llvm-cov 采集全工作区覆盖率基线与 LCOV 报告
  bench [ARGS...]            运行 criterion 基准 (默认 --all-features)
  policy [--offline]         运行 cargo-deny 与 cargo-semver-checks (默认最新 v* 标签，支持 --baseline-rev <rev> 或 AXUTILS_SEMVER_BASELINE_REV)
  matrix [CASE_FILTER]       运行 xtask check-deps、正交 feature 回归与 downstream_contracts
  docs-examples [--dir PATH] 运行 cargo xtask check-docs 隔离编译 Markdown 示例
  docs                       对齐 CI Documentation (全工作区 rustdoc + xtask check-docs)
  rustdoc-lint               规范审查补充检查 (全工作区 missing_docs + Rustdoc 测试)
  package                    发布前全工作区打包核验与 publish --workspace --dry-run
  ci | all                   完整非 live CI 验证 (quality + test + matrix + docs + package)
  cargo <ARGS...>            透传执行任意 cargo 命令 (如领域验证)
  shell                      进入容器交互式 bash
  build-image                仅构建验证镜像
  clean-cache                清理本脚本创建的 axutils-verify-* Docker 缓存卷
EOF
}

get_msrv_version() {
    local ver
    ver="$(sed -n 's/^[[:space:]]*rust-version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$CARGO_TOML_PATH" | head -n 1)"
    if [[ -z "$ver" ]]; then
        echo "错误: 无法从 $CARGO_TOML_PATH 解析 workspace.package.rust-version" >&2
        exit 1
    fi
    if [[ "$ver" =~ ^[0-9]+\.[0-9]+$ ]]; then
        ver="${ver}.0"
    fi
    printf '%s\n' "$ver"
}

ensure_docker_ready() {
    if ! command -v docker >/dev/null 2>&1; then
        echo "错误: 未检测到 docker CLI，请先安装 Docker。" >&2
        exit 1
    fi
    if ! docker info --format '{{.ServerVersion}}' >/dev/null 2>&1; then
        echo "错误: 无法连接 Docker 守护进程，请确认 Docker 已启动。" >&2
        exit 1
    fi
}

resolve_base_rust_image() {
    local toolchain="$1"
    local explicit_image="$2"

    if [[ -n "$explicit_image" ]]; then
        printf '%s\n' "$explicit_image"
        return
    fi
    if [[ -n "${AXUTILS_DOCKER_RUST_IMAGE:-}" ]]; then
        printf '%s\n' "$AXUTILS_DOCKER_RUST_IMAGE"
        return
    fi
    if [[ "$toolchain" == "msrv" ]]; then
        printf 'rust:%s-bookworm\n' "$(get_msrv_version)"
        return
    fi
    if docker image inspect "rust:bookworm" >/dev/null 2>&1; then
        printf 'rust:bookworm\n'
        return
    fi
    if command -v rustc >/dev/null 2>&1; then
        local ver
        ver="$(rustc --version 2>/dev/null | sed -n 's/^rustc \([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\).*/\1/p')"
        if [[ -n "$ver" ]] && docker image inspect "rust:${ver}-bookworm" >/dev/null 2>&1; then
            printf 'rust:%s-bookworm\n' "$ver"
            return
        fi
    fi
    printf 'rust:bookworm\n'
}

ensure_volume() {
    local volume="$1"
    if ! docker volume inspect "$volume" >/dev/null 2>&1; then
        docker volume create --label managed-by=axutils-docker-verify "$volume" >/dev/null
    fi
}

ensure_verify_image() {
    local image_tag="$1"
    local base_image="$2"
    local rebuild="$3"

    if [[ "$rebuild" != "1" ]] && docker image inspect "$image_tag" >/dev/null 2>&1; then
        return
    fi

    echo "==> 构建验证镜像 $image_tag (基础镜像: $base_image)"
    docker build \
        -f "$DOCKERFILE_PATH" \
        -t "$image_tag" \
        --build-arg "RUST_IMAGE=$base_image" \
        "$REPO_ROOT"
}

TOOLCHAIN="stable"
RUST_IMAGE=""
REBUILD="0"
ISOLATED="0"
BUILD_JOBS="${AXUTILS_DOCKER_JOBS:-4}"
DOCKER_CPUS="${AXUTILS_DOCKER_CPUS:-4}"
DOCKER_MEMORY="${AXUTILS_DOCKER_MEMORY:-6g}"
TEST_THREADS="${AXUTILS_TEST_THREADS:-2}"
DEV_CODEGEN_UNITS="${CARGO_PROFILE_DEV_CODEGEN_UNITS:-32}"
TEST_CODEGEN_UNITS="${CARGO_PROFILE_TEST_CODEGEN_UNITS:-32}"

while [[ $# -gt 0 ]]; do
    case "$1" in
        -h|--help)
            show_usage
            exit 0
            ;;
        --toolchain)
            TOOLCHAIN="${2:?--toolchain 缺少参数}"
            shift 2
            ;;
        --rust-image)
            RUST_IMAGE="${2:?--rust-image 缺少参数}"
            shift 2
            ;;
        --rebuild)
            REBUILD="1"
            shift
            ;;
        --isolated)
            ISOLATED="1"
            shift
            ;;
        --jobs)
            BUILD_JOBS="${2:?--jobs 缺少参数}"
            shift 2
            ;;
        --cpus)
            DOCKER_CPUS="${2:?--cpus 缺少参数}"
            shift 2
            ;;
        --memory)
            DOCKER_MEMORY="${2:?--memory 缺少参数}"
            shift 2
            ;;
        --test-threads)
            TEST_THREADS="${2:?--test-threads 缺少参数}"
            shift 2
            ;;
        *)
            break
            ;;
    esac
done

if [[ $# -eq 0 ]]; then
    show_usage
    exit 0
fi

COMMAND="$1"
shift

if [[ "$COMMAND" == "help" ]]; then
    show_usage
    exit 0
fi

if [[ "$COMMAND" == "test-msrv" ]]; then
    TOOLCHAIN="msrv"
    COMMAND="test"
fi

if [[ "$TOOLCHAIN" != "stable" && "$TOOLCHAIN" != "msrv" ]]; then
    echo "错误: 不支持的 toolchain: $TOOLCHAIN（仅支持 stable 或 msrv）" >&2
    exit 1
fi

ensure_docker_ready

if [[ "$COMMAND" == "clean-cache" ]]; then
    echo "==> 清理 axutils-verify-* Docker 缓存卷..."
    mapfile -t volumes < <(docker volume ls -q --filter "label=managed-by=axutils-docker-verify")
    if [[ ${#volumes[@]} -eq 0 ]]; then
        echo "未找到由本脚本创建的缓存卷。"
    else
        for vol in "${volumes[@]}"; do
            echo "移除缓存卷: $vol"
            docker volume rm "$vol"
        done
    fi
    exit 0
fi

BASE_IMAGE="$(resolve_base_rust_image "$TOOLCHAIN" "$RUST_IMAGE")"
if [[ "$TOOLCHAIN" == "msrv" ]]; then
    TAG_KEY="msrv-$(get_msrv_version)"
else
    TAG_KEY="$(printf '%s' "$BASE_IMAGE" | tr -c 'a-zA-Z0-9._-' '-')"
fi
IMAGE_TAG="axutils-verify:${TAG_KEY}"

ensure_verify_image "$IMAGE_TAG" "$BASE_IMAGE" "$REBUILD"

if [[ "$COMMAND" == "build-image" ]]; then
    echo "==> 镜像已就绪: $IMAGE_TAG"
    exit 0
fi

CARGO_VOLUME="axutils-verify-cargo"
TARGET_VOLUME="axutils-verify-target-${TAG_KEY}"
WORK_VOLUME="axutils-verify-work-${TAG_KEY}"

ensure_volume "$CARGO_VOLUME"
ensure_volume "$TARGET_VOLUME"
if [[ "$ISOLATED" != "1" ]]; then
    ensure_volume "$WORK_VOLUME"
fi

MOUNT_MODE="ro"
if [[ "$COMMAND" == "fmt-fix" ]]; then
    MOUNT_MODE="rw"
fi

RUN_ARGS=(
    run --rm
    "--cpus=${DOCKER_CPUS}"
    "--memory=${DOCKER_MEMORY}"
    --label managed-by=axutils-docker-verify
    -v "${REPO_ROOT}:/src:${MOUNT_MODE}"
    -v "${CARGO_VOLUME}:/cache/cargo"
    -v "${TARGET_VOLUME}:/cache/target"
    -e "AXUTILS_TEST_THREADS=${TEST_THREADS}"
    -e "RUST_TEST_THREADS=${TEST_THREADS}"
    -e "NEXTEST_TEST_THREADS=${TEST_THREADS}"
    -e "CARGO_PROFILE_DEV_CODEGEN_UNITS=${DEV_CODEGEN_UNITS}"
    -e "CARGO_PROFILE_TEST_CODEGEN_UNITS=${TEST_CODEGEN_UNITS}"
)

if [[ "$ISOLATED" == "1" ]]; then
    RUN_ARGS+=(-e "AXUTILS_WORK_DIR=/tmp/axutils-work")
else
    RUN_ARGS+=(-v "${WORK_VOLUME}:/work")
fi

if [[ -n "$BUILD_JOBS" ]]; then
    RUN_ARGS+=(-e "CARGO_BUILD_JOBS=${BUILD_JOBS}")
fi
if [[ -n "${AXUTILS_OFFLINE:-}" ]]; then
    RUN_ARGS+=(-e "AXUTILS_OFFLINE=${AXUTILS_OFFLINE}")
fi
if [[ -n "${AXUTILS_SEMVER_BASELINE_REV:-}" ]]; then
    RUN_ARGS+=(-e "AXUTILS_SEMVER_BASELINE_REV=${AXUTILS_SEMVER_BASELINE_REV}")
fi

if [[ "$COMMAND" == "shell" ]]; then
    RUN_ARGS+=(-it)
fi

exec docker "${RUN_ARGS[@]}" "$IMAGE_TAG" "$COMMAND" "$@"
