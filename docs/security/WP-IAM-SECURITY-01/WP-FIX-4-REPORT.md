# WP-RELEASE-FIX-4 实施报告 — 公网发布流水线、Deploy 配置对齐、脚本测试与 AI-PM 集成契约

- **分支**：`fix/wp-release-fix-4-ci-deploy-docs`（base: `github/main` @ `8eec27f4`）
- **覆盖缺陷**：`CI-P0-1`、`services/notification-service/Cargo.toml:61` 版本漂移、`examples/docker-deploy*` 路由/env 漂移、`scripts/fixtures/pg-sql-corpus.sql` 缺失、`docs-site/platform-user-guide/11-ai-pm-integration.md` 三层授权契约缺口
- **设计规格**：`docs/superpowers/specs/2026-12-02-wp-release-fix-4-ci-deploy-docs-design.md`

## 1. 修复内容汇总

1. **公网 Docker 发布阻断修复（`CI-P0-1`）**：
   - `services/api-gateway/Dockerfile`：将硬编码 `FROM zhcoder-docker-registry.com:8000/builder/rust:1.96-slim-musl` 改为与其他 6 个服务一致的 `ARG BUILDER_IMAGE=...` + `FROM ${BUILDER_IMAGE} AS builder`。
   - `packages/cli/lib/args.js` & `packages/cli/commands/release.js`：为 `coder release images` 增加可重复的 `--build-arg K=V` 参数并透传至 `docker-build.js`。
   - `.github/workflows/public-release.yml`：`publish-docker` 在公网 runner 先基于 `docker.io/library/rust:1.96-slim` 构建 musl builder，再以 `--build-arg BASE_REGISTRY=docker.io/library --build-arg BUILDER_IMAGE=lmms-public-rust-builder:1.96-musl` 推送，彻底消除公网构建对内网 registry 的依赖。
2. **版本与 Deploy 配置对齐**：
   - `services/notification-service/Cargo.toml:61`：`digua_jwt_ctx` 版本从 `1.8.4` 对齐为 `1.8.6`。
   - `examples/docker-deploy*/config/api-gateway/routes/{iam,token}.router.toml`：同步移除 `/v1/iam/tenants` 与 `/v1/tokens/revoke` 的 `public = true`。
   - `examples/docker-deploy*/.env.example`：补齐 `LMMS_INIT_PASSWORD`、`SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT=false` 及 `TOKEN_SERVICE_*` 管理面 allowlist 变量说明。
3. **脚本测试修复**：
   - 新增 `scripts/fixtures/pg-sql-corpus.sql`，`pnpm run test:scripts`（含 `check-pg-migrations.test.js`）全部通过。
4. **AI-PM 集成文档更新**（`docs-site/platform-user-guide/11-ai-pm-integration.md`）：
   - 改写 §11.6 明确独立三层授权边界（L1 平台级 / L2 项目级 / L3 业务审批，严禁合并替代）。
   - 补齐 6 个 Rust SDK 选型与 Token 边界表、管理面 allowlist 说明及 401/403/404 与 `common-error` 处理约定。
