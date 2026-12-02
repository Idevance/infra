# 移除 prue_backend 服务与关联引用（remove-prue-backend）

> 日期：2026-12-02 ｜ 类型：服务退场 spec
> 决策来源：用户裁决（2026-12-02）——`prue_backend` 已无消费方，彻底移除（参照 2026-11-06 `config-service` 移除先例 `538c65ad`）。

## 范围

### 1. 直接删除的目录与专用文件
- `services/prue_backend/`（Rust 服务整体）
- `sdk/prue-services/`（npm TS SDK `@digua/prue-services`）
- `services/api-gateway/config/routes/prue_backend.router.toml`
- `examples/docker-deploy/config/api-gateway/routes/prue_backend.router.toml`
- `examples/docker-deploy-full/config/api-gateway/routes/prue_backend.router.toml`
- `examples/docker-deploy-full/config/observability/grafana/dashboards/prue_backend.json`
- `infrastructure/observability/config/grafana/dashboards/prue_backend.json`
- `tests/e2e/api/cases/menu-configs.yaml`
- `docs-site/guides/prue-backend-env.md`

### 2. Workspace / 清单 / 契约 / Rust 代码
- `Cargo.toml`、`Cargo.lock`、`deny.toml`、`release.toml` 注释
- `pnpm-workspace.yaml`、`package.json`、`pnpm-lock.yaml`
- `contracts/db-conventions.md`（移除 `prue_` 表前缀说明；`contracts/*.yaml` 无 prue 项）
- `libs/common-db/tests/pg_migration_test.rs`（移除引用 `services/prue_backend/migrations/` 的断言与测试）、`libs/common-db/src/migration_state.rs`（注释更新）
- `services/api-gateway/`：`src/config.rs`、`config/api-gateway.toml`、`config/rate-limits.toml`、`tests/rate_limit_test.rs`、`AGENTS.md`、`README.md`
- `services/token-service/`：`config/service-bootstrap.json`、`src/models/bootstrap_token.rs`、`src/models/service_jwt_grant.rs`、`tests/bootstrap_seed_config_test.rs`、`tests/consumer_grant_matrix_test.rs`

### 3. CLI / 脚本 / CI / E2E
- `packages/cli/lib/{docker-build,image-env,sdk-publish}.js`、`packages/cli/test/{docker-build,release}.test.js`
- `scripts/{lib/services,dump-openapi-specs,test-logic,check-dev-env,ci-local-run,check-db-naming,check-db-naming.test,update-image-env.test}.js`
- `.github/workflows/dialect-matrix.yml`、`.gitlab-ci.yml`
- `tests/e2e/shared/db/reset.ts`、`tests/e2e/{AGENTS,README}.md`

### 4. 部署单元与开发环境
- `examples/docker-deploy/` 与 `examples/docker-deploy-full/`（compose、`.env.example`、`.image.env` 经 `update-image-env.js` 重生成、`api-gateway`、`token-service/service-bootstrap.json.example`、`observability/nginx`、`start.sh`/`start.ps1`）
- `examples/tests/test-start-prechecks.sh`
- `infrastructure/lmms-dev/`（compose、`.env*.example`、`start.sh`/`start.ps1`）、`infrastructure/observability/config/nginx/nginx.conf.template`

### 5. 活跃文档与 Skill
- 根 `AGENTS.md`、`README.md`、`sdk/README.md`、`docs/deploy-topologies.md`
- `docs-site/.vitepress/config.mts`、`docs-site/ai-context.md` 及其他引用 `prue_backend` 的活跃指南/手册/runbook
- `.agents/skills/` 中列出服务清单或表前缀清单的 skill

## 非目标
- 不修改历史归档记录：`docs/superpowers/`、`docs/testing/`、`docs/releases/`、`docs/security/`、`artifacts/`、`done.md`、`TODO.md`、`WP-*.md`。
- 不修改 `libs/common-db` 的 SQLite 能力本身（`digua_common_db --features sqlite` 仍保留用于通用方言测试）。

## 验收
1. 全部 CI 门禁通过：`check-service-standard.js`、`check-spec.js`、`contracts-gen.js --check`、`check-db-naming.js`、`check-pg-migrations.js`、`update-image-env.js --check`、`dump-openapi-specs.js` 无漂移。
2. JS 测试全绿：`packages/cli` 单测、`scripts/*.test.js`、`pnpm run packages:build`、`examples/tests/test-start-prechecks.sh`。
3. Rust 工作区编译与核心单测通过：`cargo check --workspace --tests`、`cargo test -p api_gateway --lib`、`cargo test -p api_gateway --test rate_limit_test`、`cargo test -p token_service --lib`、`cargo test -p digua_common_db --lib`、`node scripts/test-logic.js`。
4. 活跃代码与配置中 `git grep -i prue` 清零（仅保留历史归档及必要代码风格注释除外）。
