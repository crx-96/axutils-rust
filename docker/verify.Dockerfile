# axutils 本地隔离验证镜像
# 补齐原生依赖编译工具链（aws-lc-sys / libsqlite3-sys / ring 等）及 rustfmt / clippy /
# llvm-tools-preview / cargo-nextest / cargo-llvm-cov / cargo-deny / cargo-semver-checks，
# 使本地验证环境与 GitHub Actions Linux CI 保持一致。
ARG RUST_IMAGE=rust:bookworm
FROM ${RUST_IMAGE}

ARG NEXTEST_VERSION=0.9.154
ARG LLVM_COV_VERSION=0.9.4
ARG DENY_VERSION=0.22.3
ARG SEMVER_CHECKS_VERSION=0.52.0

ENV DEBIAN_FRONTEND=noninteractive \
    CARGO_HOME=/cache/cargo \
    CARGO_TARGET_DIR=/cache/target \
    CARGO_TERM_COLOR=always \
    RUST_BACKTRACE=1

# 安装 C/C++、汇编、绑定生成、下载解压、源码增量同步和 MSRV 解析工具
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential \
        ca-certificates \
        clang \
        cmake \
        curl \
        git \
        libclang-dev \
        nasm \
        perl \
        pkg-config \
        python3 \
        rsync \
        xz-utils \
    && rm -rf /var/lib/apt/lists/*

# 安装格式、Lint 与源码覆盖率所需 LLVM 工具链组件
RUN rustup component add rustfmt clippy llvm-tools-preview

# 将 Cargo 验证工具安装到 /usr/local/bin（避免被运行期挂载的 /cache/cargo 卷遮蔽）。
# 优先拉取官方预编译二进制包；若目标架构或网络不可达，则回退到源码 locked 安装。
RUN set -eux; \
    arch="$(uname -m)"; \
    install_tool() { \
        bin="$1"; crate="$2"; ver="$3"; url="$4"; \
        tmp="$(mktemp -d)"; \
        if curl -fsSL --retry 3 --connect-timeout 15 "$url" -o "$tmp/pkg.tar.gz" \
            && tar -xzf "$tmp/pkg.tar.gz" -C "$tmp"; then \
            found="$(find "$tmp" -type f -name "$bin" | head -n 1)"; \
            if [ -n "$found" ]; then \
                install -m 0755 "$found" "/usr/local/bin/$bin"; \
                rm -rf "$tmp"; \
                return 0; \
            fi; \
        fi; \
        rm -rf "$tmp"; \
        CARGO_HOME=/tmp/tool-cargo CARGO_TARGET_DIR=/tmp/tool-target \
            cargo install --locked --root /usr/local "$crate" --version "$ver"; \
        rm -rf /tmp/tool-cargo /tmp/tool-target; \
    }; \
    install_tool cargo-nextest cargo-nextest "${NEXTEST_VERSION}" \
        "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-${NEXTEST_VERSION}/cargo-nextest-${NEXTEST_VERSION}-${arch}-unknown-linux-gnu.tar.gz"; \
    install_tool cargo-llvm-cov cargo-llvm-cov "${LLVM_COV_VERSION}" \
        "https://github.com/taiki-e/cargo-llvm-cov/releases/download/v${LLVM_COV_VERSION}/cargo-llvm-cov-${arch}-unknown-linux-gnu.tar.gz"; \
    install_tool cargo-deny cargo-deny "${DENY_VERSION}" \
        "https://github.com/EmbarkStudios/cargo-deny/releases/download/${DENY_VERSION}/cargo-deny-${DENY_VERSION}-${arch}-unknown-linux-musl.tar.gz"; \
    install_tool cargo-semver-checks cargo-semver-checks "${SEMVER_CHECKS_VERSION}" \
        "https://github.com/obi1kenobi/cargo-semver-checks/releases/download/v${SEMVER_CHECKS_VERSION}/cargo-semver-checks-${arch}-unknown-linux-gnu.tar.gz"; \
    cargo nextest --version; \
    cargo llvm-cov --version; \
    cargo deny --version; \
    cargo semver-checks --version

# 准备缓存与隔离工作副本目录
RUN mkdir -p /cache/cargo /cache/target /work

COPY docker/verify-entrypoint.sh /usr/local/bin/axutils-verify-entrypoint
# 兼容 Windows CRLF 检出，避免容器内执行脚本因行尾报错
RUN sed -i 's/\r$//' /usr/local/bin/axutils-verify-entrypoint \
    && chmod +x /usr/local/bin/axutils-verify-entrypoint

WORKDIR /work
ENTRYPOINT ["/usr/local/bin/axutils-verify-entrypoint"]
CMD ["help"]
