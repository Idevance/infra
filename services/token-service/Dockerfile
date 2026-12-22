ARG BASE_REGISTRY=zhcoder-docker-registry.com:8000/official

# builder 镜像可覆盖（默认值 = 内网发布镜像，离线/公共源构建时用 --build-arg BUILDER_IMAGE=...）
ARG BUILDER_IMAGE=zhcoder-docker-registry.com:8000/builder/rust:1.100.1-slim-musl-v4
FROM ${BUILDER_IMAGE} AS builder
USER root
WORKDIR /app

COPY Cargo.toml Cargo.lock ./
COPY .cargo .cargo
ENV CARGO_CREDENTIALS_PATH=/app/.cargo/credentials.toml
COPY libs ./libs
COPY services ./services
COPY sdk ./sdk
COPY infrastructure/vendor/swagger-ui-v5.17.14.zip /tmp/swagger-ui.zip

ENV SWAGGER_UI_DOWNLOAD_URL=file:///tmp/swagger-ui.zip

RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=cargo-target-token-service,target=/app/target,sharing=locked \
    CARGO_NET_GIT_FETCH_WITH_CLI=true cargo build --release --target x86_64-unknown-linux-musl -p token_service --bin token_service --bin keytool && \
    cp /app/target/x86_64-unknown-linux-musl/release/token_service /app/token_service && \
    cp /app/target/x86_64-unknown-linux-musl/release/keytool /app/keytool

ARG BASE_REGISTRY=zhcoder-docker-registry.com:8000/official
FROM ${BASE_REGISTRY}/alpine:3.21
RUN apk add --no-cache ca-certificates curl
WORKDIR /app
COPY --from=builder /app/token_service /app/token_service
# keytool: offline keystore ops (inspect/rotate/retire/delete/backup/restore)
COPY --from=builder /app/keytool /app/keytool
COPY --from=builder /app/services/token-service/config /app/config
RUN mkdir -p /app/keys
ENV RUST_LOG=token_service=debug

# start-period 60s: on a fresh volume the first boot generates the RSA key
# pair and runs migrations before /health answers; dependents gate on
# service_healthy, and 20s made `docker compose up` abort with
# "dependency token-service failed to start" on every cold start.
HEALTHCHECK --interval=15s --timeout=3s --retries=5 --start-period=60s \
  CMD curl -f http://127.0.0.1:8082/health || exit 1

CMD ["/app/token_service"]
