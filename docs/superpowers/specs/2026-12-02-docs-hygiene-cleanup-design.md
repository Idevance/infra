# 文档卫生清理工单设计（docs hygiene cleanup）

> 日期：2026-12-02 ｜ 类型：轻量 spec（纯引用清理，无行为变更）
> 来源：docs-site 全站重写（`docs/docs-site-rewrite` 分支，commit `ae3d83f9`）中发现范围外的失效引用。
> 工单：根 `TODO.md`「文档卫生清理工单（2026-12-02）」。

## 问题

docs-site 重写核验过程中确认以下范围外文件仍引用已删除的目录 / 脚本 / 组件，按"引用不存在的东西"清理：

| 文件 | 失效引用 | 处置 |
|---|---|---|
| 根 `AGENTS.md` | `.trae/rules/*`、`.trae/skills/*`（5 个平台 skill）、`run-tests-docker.js`、`dev:infra`、`cfg_` 前缀、`libs/digua_common-error` 旧路径、`MySqlOutboxRepo`、`auth-rules.md`、"其余服务仅 MySQL" | 删 / 改写为当前事实 |
| `package.json` | `dev:pg` 指向不存在的 `infrastructure/lmms-postgres-dev`；`bench:config`、`sdk:generate:config` 指向已移除的 config-service | 删 `dev:pg` 与两个 config 脚本；`dev:mysql` 改指实际存在的 `infrastructure/lmms-dev/` |
| `.gitlab-ci.yml` | 4 个 job 引用已删脚本：`check-doc-links.js`、`reconcile-todo-docs.js`、`check-java-sdk-drift.js`、`e2e-migration-state.js` | 删 4 个 job（CI 被暂停期间它们是幽灵；即使手动开启也会必然失败） |
| `.pre-commit-config.yaml` | `check-doc-links.js`（不存在）、`dump-openapi-specs.sh`（只有 .js 版） | 删 hook / 改 `node scripts/dump-openapi-specs.js` |
| `docs/deploy-topologies.md` | `infrastructure/{infra,services,observability}/`、`scripts/start-prod.sh`、`pnpm run dev:infra`、`libs/digua-common-consul` | 整篇重写为 examples 两单元 + 三个基础设施单元的当前拓扑；保留仍有效的跨主机寻址契约与 `.image.env` 钉版机制 |
| `services/api-gateway/AGENTS.md` | egress 段含 `config-service:8081`、`infrastructure/config/` 路径 | 改为当前默认 egress 表（含 `pm-api:8090`、file 走部署单元 override） |
| `services/token-service/AGENTS.md` | "revoke 写 Redis 黑名单"（实际写 DB 表）、`digua_common_config::Loader`（实际手写 env overlay）、registrator sidecar | 改为代码现状 |
| `services/file-service/AGENTS.md` | `SERVER_PORT` 默认 8080（代码为 8082） | 修正 |

## 非目标

- 不修改 `docs/prism/`、`docs/releases/`、`docs/architecture/` 等历史目录（列入 TODO 未清项）。
- 不恢复已删除的脚本（如需 `check-doc-links` 类门禁，另行立项，可基于 docs-site 重写时的链接校验工具）。
- 不动 `tests/e2e/README.md`、`sdk/*/README.md`、`.agents/skills/*/SKILL.md`（列入 TODO 未清项）。

## 验收

- `package.json` 为合法 JSON；`node --test scripts/check-db-naming.test.js scripts/check-pg-migrations.test.js scripts/update-image-env.test.js` 通过。
- `.gitlab-ci.yml` 无对不存在脚本的引用（grep 清零）。
- `node scripts/check-service-standard.js`、`node scripts/check-spec.js`、`node scripts/contracts-gen.js --check`、`node scripts/update-image-env.js --check` 全绿（清理未破坏门禁）。
