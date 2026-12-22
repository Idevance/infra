ARG BASE_REGISTRY=zhcoder-docker-registry.com:8000/official

# builder 镜像可覆盖（默认值 = 内网发布镜像，离线/公共源构建时用 --build-arg BUILDER_IMAGE=...）
ARG BUILDER_IMAGE=zhcoder-docker-registry.com:8000/builder/rust:1.100.1-slim-musl-v4
FROM ${BUILDER_IMAGE} AS builder

USER root
WORKDIR /app

COPY infrastructure/vendor/swagger-ui-v5.17.14.zip /tmp/swagger-ui.zip
ENV SWAGGER_UI_DOWNLOAD_URL=file:///tmp/swagger-ui.zip

COPY . .

ENV CARGO_CREDENTIALS_PATH=/app/.cargo/credentials.toml

RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=cargo-target-iam-service,target=/app/target,sharing=locked \
    cargo build --release --target x86_64-unknown-linux-musl --bin iam_service --bin iam_reset_password -p iam_service && \
    cargo build --release --target x86_64-unknown-linux-musl -p iam_outbox_publisher && \
    cp /app/target/x86_64-unknown-linux-musl/release/iam_service /app/iam_service && \
    cp /app/target/x86_64-unknown-linux-musl/release/iam_reset_password /app/iam_reset_password && \
    cp /app/target/x86_64-unknown-linux-musl/release/iam_outbox_publisher /app/iam_outbox_publisher

ARG BASE_REGISTRY=zhcoder-docker-registry.com:8000/official
FROM ${BASE_REGISTRY}/alpine:3.21

RUN apk add --no-cache ca-certificates curl

COPY --from=builder /app/iam_service /usr/local/bin/iam_service
COPY --from=builder /app/iam_outbox_publisher /usr/local/bin/iam_outbox_publisher
# 容器内运维 CLI：docker exec 进容器重置用户密码（不监听端口、不注册路由）
COPY --from=builder /app/iam_reset_password /usr/local/bin/iam_reset_password

# 角色感知健康探针：这张镜像同时承载服务端（iam_service，8081）与 worker
# （iam_outbox_publisher，无端口），单一 HEALTHCHECK 无法同时覆盖两者。
COPY infrastructure/docker/healthcheck.sh /usr/local/bin/healthcheck.sh
RUN chmod +x /usr/local/bin/healthcheck.sh

# Note: no COPY of config.yaml. The default config is embedded in the binary
# via `include_str!("../config/config.default.yaml")` (see src/config.rs) and
# is written to CONFIG_PATH on first boot if the file is absent. Runtime
# overrides come from env vars (see services/iam-service/AGENTS.md).

EXPOSE 8081

ENV HEALTHCHECK_PORT=8081

HEALTHCHECK --interval=15s --timeout=3s --retries=5 --start-period=20s \
  CMD /usr/local/bin/healthcheck.sh

CMD ["iam_service"]
