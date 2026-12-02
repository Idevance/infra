# 统一多方言服务镜像设计（取消 `-pg` 镜像变体）

- 日期：2026-12-02
- 状态：实施中
- 关联决策：覆盖早期「`postgres` 不进 default、PG 镜像独立加 `-pg` 后缀」的历史约定

## 1. 背景与动机

此前 6 个带数据库的服务默认只启用 `mysql` Cargo feature，通过 Dockerfile 的 `ARG SERVICE_FEATURES=mysql` 与构建脚本的 `--dialect pg` 产出两套镜像：

- 无后缀镜像（`:<ver>`）：只编入 MySQL 驱动，运行时即使配置 PostgreSQL 连接串也无法工作。
- `-pg` 镜像（`:<ver>-pg`）：由于 `cargo build --features postgres` 未传 `--no-default-features`，实际已同时编入 MySQL 与 PostgreSQL 驱动，运行时本就通过 `DB_TYPE` / 连接串选择方言。

同时维护两套镜像标签与 `release.toml [release].dialect` 拆批构建逻辑增加理解成本与运维负担，且 `-pg` 变体本质上已是双驱动镜像。

## 2. 目标与范围

将 MySQL 与 PostgreSQL 驱动统一纳入默认构建，合并为单一服务镜像，取消 `-pg` 后缀与方言分批发布流程：

1. **服务 Cargo features**：
   - `audit-service`、`file-service`、`iam-service`、`iam-outbox-publisher`、`notification-service`、`token-service`：`default = ["mysql", "postgres"]`。
   - `prue_backend`：`default = ["mysql", "postgres", "sqlite"]`。
   - 保留 `mysql` / `postgres` / `sqlite` 同名 feature 转发，以兼容 `db_*!` 宏的 `#[cfg(feature = ...)]` 求值以及 CI/单测显式传 `--features` 的用法。
2. **Dockerfile**：6 个带 DB 服务的 `Dockerfile` 移除 `ARG SERVICE_FEATURES` 与 `--features "${SERVICE_FEATURES}"`，直接走默认 feature 构建。
3. **构建与发布工具**：
   - `release.toml` 移除 `[release] dialect`。
   - `packages/cli/lib/release-toml.js` 移除 `dialect` 解析与校验。
   - `packages/cli/lib/docker-build.js` 移除 `DIALECTS`、`DB_SERVICES`、`--dialect`、`SERVICE_FEATURES` 透传以及 `-pg` / `pg-latest` 标签逻辑；所有服务统一产出 `:<ver>` 与 `:latest`。
   - `packages/cli/lib/image-env.js` 移除 `DIALECT_SUFFIX`、`hasDialect` 与 `dialect` 参数；所有平台镜像统一无后缀；提供 `deriveVersion`（同时更新调用点）。
   - `packages/cli/commands/release.js` 取消按方言拆两批的逻辑，`release images` 单批构建全部 7 个平台服务（`imageEnv.SERVICES`），`release status` 展示简化为镜像源。
   - `scripts/update-image-env.js` 移除 `--dialect` 参数与方言判断。
   - `.gitlab-ci.yml` 移除重复的 `--dialect pg` 构建命令。
   - `examples/docker-deploy/.image.env` 与 `examples/docker-deploy-full/.image.env` 统一更新为无后缀标签。
4. **测试与验证**：
   - 更新 `packages/cli/test/docker-build.test.js`、`packages/cli/test/release.test.js`、`scripts/update-image-env.test.js`。
   - 验证 `cargo check --workspace`、`pnpm run test:cli`、`pnpm run test:scripts`、`node scripts/update-image-env.js --check` 及 CI 门禁全绿。

## 3. 风险与权衡

- **二进制体积**：无后缀镜像新增 `sqlx/postgres` 驱动，与此前 `-pg` 镜像体积等价，运行时内存无明显差异。
- **兼容性**：项目处于开发阶段无生产包袱；历史已推送的 `*-pg` 镜像仍留在内网仓库中，不会破坏尚未升级钉版的旧环境，新版本起全部统一为无后缀标签。
