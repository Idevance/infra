ARG BASE_REGISTRY=zhcoder-docker-registry.com:8000/official

# builder 镜像可覆盖（默认值 = 内网发布镜像，公网/离线构建时传 --build-arg BUILDER_IMAGE=...）
ARG BUILDER_IMAGE=zhcoder-docker-registry.com:8000/builder/rust:1.100.1-slim-musl-v4
FROM ${BUILDER_IMAGE} AS builder
USER root
WORKDIR /app

# 阶段1: 只复制依赖文件，构建依赖层（利用 Docker 缓存）
COPY Cargo.toml Cargo.lock ./
COPY .cargo .cargo
ENV CARGO_CREDENTIALS_PATH=/app/.cargo/credentials.toml
COPY libs ./libs
COPY services ./services
COPY sdk ./sdk

# 预编译依赖（仅当 Cargo.toml/Cargo.lock 变化时重新执行）
RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=cargo-target-api-gateway,target=/app/target,sharing=locked \
    cargo build --release --target x86_64-unknown-linux-musl -p api_gateway --jobs 8 && \
    cp /app/target/x86_64-unknown-linux-musl/release/api_gateway /app/api_gateway

# 阶段2: 复制源代码并编译
COPY services/api-gateway/src ./services/api-gateway/src

ARG BASE_REGISTRY=zhcoder-docker-registry.com:8000/official
FROM ${BASE_REGISTRY}/alpine:3.21
RUN apk add --no-cache ca-certificates wget
WORKDIR /app
COPY --from=builder /app/api_gateway /app/api_gateway
ENV RUST_LOG=api_gateway=debug

EXPOSE 3000

HEALTHCHECK --interval=15s --timeout=3s --retries=5 --start-period=20s \
  CMD wget --spider -q http://127.0.0.1:3000/health || exit 1

CMD ["/app/api_gateway", "serve", "--routes", "/app/config/api-gateway/routes"]
