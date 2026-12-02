# WP-RELEASE-FIX-4 设计规格：公网发布流水线、Deploy 配置对齐、脚本测试与 AI-PM 集成契约收口

- **日期**：2026-12-02
- **覆盖缺陷**：`CI-P0-1`、`services/notification-service/Cargo.toml:61` 版本漂移、`examples/docker-deploy*` 公开路由与 `.env.example` 漂移、`scripts/fixtures/pg-sql-corpus.sql` 缺失、`docs-site/platform-user-guide/11-ai-pm-integration.md` 三层授权契约缺口

## 1. 目标

1. 修复 `CI-P0-1`：
   - `services/api-gateway/Dockerfile` 改用可覆盖的 `ARG BUILDER_IMAGE=...` + `FROM ${BUILDER_IMAGE} AS builder`（与其他 6 个服务对齐）。
   - `packages/cli` 的 `coder release images` 新增 `--build-arg K=V`（可重复）透传至 `docker-build.js`。
   - `.github/workflows/public-release.yml` `publish-docker` 在公网 runner 上使用公网 `docker.io/library/rust:1.96-slim` 构建 musl builder 并传入 `--build-arg BASE_REGISTRY=docker.io/library --build-arg BUILDER_IMAGE=...`，不再访问内网 `zhcoder-docker-registry.com:8000`。
2. 对齐 `services/notification-service/Cargo.toml:61` `digua_jwt_ctx` 版本为 `1.8.6`。
3. 同步两套 `examples/docker-deploy*/config/api-gateway/routes/{iam,token}.router.toml`（移除 `/v1/iam/tenants` 与 `/v1/tokens/revoke` 的 `public = true`）及 `.env.example`（补齐安全门禁变量说明）。
4. 补齐 `scripts/fixtures/pg-sql-corpus.sql` 使 `pnpm run test:scripts` 100% 通过。
5. 更新 `docs-site/platform-user-guide/11-ai-pm-integration.md`：明确独立三层授权边界（L1 平台级 / L2 项目级 / L3 业务审批）、6 个 Rust SDK 选型与 Token 边界表、管理面 allowlist 配置以及 401/403/404 与 `common-error` 处理规范。
