# axutils 本地隔离验证镜像
# 补齐原生依赖编译工具链（aws-lc-sys / libsqlite3-sys / ring 等）及 rustfmt / clippy，
# 使本地验证环境与 GitHub Actions Linux CI 保持一致。
ARG RUST_IMAGE=rust:bookworm
FROM ${RUST_IMAGE}

ENV DEBIAN_FRONTEND=noninteractive \
    CARGO_HOME=/cache/cargo \
    CARGO_TARGET_DIR=/cache/target \
    CARGO_TERM_COLOR=always \
    RUST_BACKTRACE=1

# 安装 C/C++、汇编、绑定生成、源码增量同步和 MSRV 解析工具
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential \
        ca-certificates \
        clang \
        cmake \
        git \
        libclang-dev \
        nasm \
        perl \
        pkg-config \
        python3 \
        rsync \
    && rm -rf /var/lib/apt/lists/*

# 安装格式与 Lint 组件，保持与 CI 一致
RUN rustup component add rustfmt clippy

# 准备缓存与隔离工作副本目录
RUN mkdir -p /cache/cargo /cache/target /work

COPY docker/verify-entrypoint.sh /usr/local/bin/axutils-verify-entrypoint
# 兼容 Windows CRLF 检出，避免容器内执行脚本因行尾报错
RUN sed -i 's/\r$//' /usr/local/bin/axutils-verify-entrypoint \
    && chmod +x /usr/local/bin/axutils-verify-entrypoint

WORKDIR /work
ENTRYPOINT ["/usr/local/bin/axutils-verify-entrypoint"]
CMD ["help"]
