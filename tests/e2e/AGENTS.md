# tests/e2e AI 协作指南

## 强约束：基础设施来源

**所有 e2e 测试必须基于仓库内两个部署单元运行**（详见 `docs/deploy-topologies.md`）：

- infra 基座：`infrastructure/infra-mysql/`（consul / mysql / redis / rabbitmq）
- 业务服务组：`infrastructure/lmms-dev/`（api-gateway / token / iam / notification / audit / prue / file + 两个 outbox publisher）

容器挂同一 external network `superpowers`。**禁止**用其它临时 compose 路径启动服务后跑 e2e。

## 启动与运行

> ⚠️ **必须先以 dev 叠加片启动 infra 基座**——它把 3306 等端口发布到宿主。e2e 的 `globalSetup` 从宿主机直连 `localhost:3306` 重置库，**只起业务组或漏掉 `--dev` 会卡在 ECONNREFUSED**。

```bash
# 1. infra 基座（consul 8500 / mysql 3306 / redis 6379 / rabbitmq 5672 发布到宿主）
cd infrastructure/infra-mysql && cp -n .env.example .env && ./start.sh --dev && cd ../..

# 2. 业务服务组（api-gateway:3000 为主入口）
cd infrastructure/lmms-dev && cp -n .env.example .env && ./start.sh && cd ../..

# 3. 确认服务端口
# api-gateway  3000   mysql        3306
# token        8082   redis        6379
# notification 8083   consul       8500
# audit        8084
# iam          9081
# prue_backend 8087
# file         8086

# 4. 跑 e2e
pnpm -C tests/e2e install
pnpm -C tests/e2e test          # 全量（API 数据驱动）
pnpm -C tests/e2e test:api      # 仅 API 数据驱动
```

> 历史说明：框架不再随附前端控制台，原 Playwright UI 测试套件（`ui/`）已随 PRISM console 移除。

## 环境变量（指向 infrastructure）

| 变量 | 默认 | 说明 |
|---|---|---|
| `E2E_BASE_URL` | `http://localhost:3000` | infrastructure-api-gateway |
| `E2E_ADMIN_USER` | `e2eadmin` | globalSetup 自注册 |
| `E2E_ADMIN_PASS` | `P@ssw0rd!` | globalSetup 自注册 |
| `E2E_DEBUG` | `0` | 1=请求/响应日志 |

## 测试结构

全部数据驱动，用例写在 YAML，无手写 `*.e2e.test.ts` 套件。

- `shared/` 共享设施：`config.ts` / `db/reset.ts`（resetBase/resetBusiness）/ `data/cases.ts`（读 yaml+占位符+断言）/ `report/writer.ts`（xlsx 报告）
- `api/`：直连网关。`globalSetup.ts` 注册并登录 admin，`runner/run.e2e.test.ts` 遍历 `cases/*.yaml`
- 新增用例 = 编辑 `api/cases/*.yaml`，无需改执行器

## 调试

```powershell
$env:E2E_DEBUG=1
pnpm -C tests/e2e test:api
```

## AI 操作边界

- 改 `tests/e2e/**` 即可修测试
- **禁止** 改 `services/<svc>/src/`、`libs/`、`sdk/` 业务源码
- 改部署单元路由配置后必须 `cargo run -p api-gateway -- validate --routes examples/docker-deploy-full/config/api-gateway/routes`
