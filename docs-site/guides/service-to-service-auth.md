# Service-to-Service Authentication (Phase 5-B)

> **Status**: Active since 2026-07-07 (phase5b). Supersedes Consul Connect mTLS (phase5a, deprecated).

## Overview

After phase5a-2 (dephase Consul Connect), service-to-service authn moved from mTLS sidecar to **JWT-based**:

- **User JWT**: gateway issues after login; `aud: "user"`; verified by all services via JWKS
- **Service JWT**: token-service issues via `POST /tokens/service-jwt`; `aud: "<target>"`; used for internal calls (notification→iam, token→iam)

## Architecture

```
[Startup]
  service → GET JWKS from token-service:8082/.well-known/jwks.json
  service → POST /tokens/service-jwt (with bootstrap token) → cached service-jwt

[Inbound request]
  Authorization: Bearer <user-jwt or service-jwt>
  → Principal extractor (jwt-ctx) verifies signature via JWKSCache
  → /iam/internal/* also requires aud="iam-service" (verify_aud middleware)

[Outbound call]
  ResilientClient or manual header injection
  → Authorization: Bearer <service-jwt for target>
```

## Bootstrap Tokens

Each business service has a pre-shared `SERVICE_BOOTSTRAP_TOKEN` (32-byte random). At startup, the service exchanges it for a short-lived service-jwt (1h TTL) via `POST /tokens/service-jwt`.

### 存储位置（2026-11-09 起）

token-service 把 bootstrap token 持久化到 **`token_bootstrap_tokens`** 表（V003 迁移）：

| 列 | 说明 |
|---|---|
| `owner` | 主键。服务名，签出的 JWT 的 `sub` 即此值 |
| `token_hash` | **SHA-256 hex 摘要**（WP-LMMS-CONSUMER-BOOTSTRAP-FIX1 / V008 迁移起；库中不存明文 token） |
| `status` | `active` / `disabled`；非 active 一律拒绝 |
| `expires_at` | 可空。NULL = 永久 |
| `last_used_at` | 最近命中时间（预留运维审计） |

启动时自动 seed（`models/bootstrap_token.rs::seed_bootstrap_tokens`）：

- **来源优先级（FIX1 起）**：`SERVICE_BOOTSTRAP_FILE`（JSON 文件：`{"services":[{"owner","token"}]}`；文件缺失自动生成随机 secret）→ 内置 dev 默认值（**仅当** `SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT=true` 显式 opt-in）。
- **fail-closed**：FILE 未设置且未 opt-in → **拒绝启动**；seed 文件内容非法（JSON / 重复 owner / 空 token）→ **拒绝启动**；旧 CSV env（`SERVICE_BOOTSTRAP_TOKENS` / `SERVICE_BOOTSTRAP_OWNERS`）非空且 FILE 未设置 → **拒绝启动** + 迁移指引。绝不静默回退到硬编码 dev token。
- **幂等 + 不覆盖**：按 `owner` 补插——表里已有该 owner 则不动。因此运维 rotate 过的 token 不会被重启冲掉。

### 新增一个服务时怎么加 token

两种方式，**推荐 B**（更省事）：

**A. 直接写 DB**（临时/一次性，立即生效，不用重启 token-service）
```sql
INSERT INTO token_bootstrap_tokens (owner, token_hash, status)
VALUES ('my-new-service', 'dev-bt-my-new-service', 'active');
```

**B. 写 seed JSON 文件 + 重启 token-service**（正式做法，WP-LMMS-CONSUMER-BOOTSTRAP-FIX1 起）
1. 编辑 dev 栈 seed 文件 `services/token-service/config/service-bootstrap.json`（lmms-dev compose 已挂载），加一行 `{"owner": "my-new-service", "token": "dev-bt-my-new-service"}`；生产部署单元编辑各自 `config/token-service/service-bootstrap.json`（模板在仓库 `*.json.example`）。
   - 生产/正式环境 token 用强随机值；`DEFAULT_DEV_BOOTSTRAP` 仅 dev opt-in 后作为兜底，不需要为新服务改代码。
2. 业务服务自己的 env 加 `SERVICE_BOOTSTRAP_TOKEN: "${MY_NEW_DEV_BT}"`（docker-compose + `.env`），值与 seed 文件中该 owner 的 token 一致。
3. 重启 token-service（seed 按 owner 幂等补插）+ 重启新服务。
4. 在管理面为该 owner 创建 audience grant（没有 grant 时 service-jwt 签发面 403）。

> ⚠️ 旧 CSV env（`SERVICE_BOOTSTRAP_TOKENS` / `SERVICE_BOOTSTRAP_OWNERS`）已下线且检测到即拒绝启动——存量部署升级时把 CSV 对 1:1 迁入 seed JSON 后删除两个 env。

### 管理端点（Phase 3）

两套路由共用同一份业务逻辑（`routes/bootstrap_token_admin.rs` 的 `ops` 模块）：

| 路由前缀 | 鉴权 | 用途 |
|---|---|---|
| `/admin/bootstrap-tokens*` | service-jwt（`aud=token-service`） | CI / 运维脚本 |
| `/v1/admin/bootstrap-tokens*` | user-jwt + 权限码 | **Web UI（浏览器）** |

Web UI 走 api-gateway（`token.router.toml` 已配 `/v1/admin/bootstrap-tokens*` → token-service 同名路径，protected = 需登录）。

**权限码**（`contracts/permissions.yaml` → `libs/authz/src/perms.rs`）：

| 权限码 | 覆盖操作 |
|---|---|
| `TOKEN_BOOTSTRAP_READ` | 列表 / 查单条 |
| `TOKEN_BOOTSTRAP_CREATE` | 新建 |
| `TOKEN_BOOTSTRAP_UPDATE` | rotate / 启停 |
| `TOKEN_BOOTSTRAP_DELETE` | 删除 |

| 端点 | 方法 | 所需权限码 | 说明 |
|---|---|---|---|
| `/v1/admin/bootstrap-tokens` | GET | READ | 列表（**不含明文 token**）；支持 `?keyword=` `?status=` 过滤 |
| `/v1/admin/bootstrap-tokens` | POST | CREATE | 新建，返回明文一次（owner 已存在 → 409） |
| `/v1/admin/bootstrap-tokens/{owner}` | GET | READ | 查单条元数据（不含明文） |
| `/v1/admin/bootstrap-tokens/{owner}` | DELETE | DELETE | 删除（含宽限期遗留行） |
| `/v1/admin/bootstrap-tokens/{owner}/rotate` | POST | UPDATE | 换新 token，返回明文一次；body `{"grace_period_sec": N}` |
| `/v1/admin/bootstrap-tokens/{owner}/status` | PUT | UPDATE | 启用 / 禁用；body `{"status": "active\|disabled"}` |

权限码不足 → **403**；缺 Bearer → 401。

**rotate 的宽限期**（body 里的 `grace_period_sec`）：

| N | 行为 |
|---|---|
| `0`（默认） | 旧 token **立即失效** |
| `> 0` | 旧 token 保留到 `now + N` 秒——**新旧 token 并存**，服务可逐个重启平滑切换 |

宽限期实现：旧 token 另起一行（owner 加 `#old` 后缀）存放，带 `expires_at`；到期后校验 SQL 自动拒绝，`purge_expired_grace_rows` 可清理残留。

**Web UI 调用示例**（经网关，`Authorization` 传登录后的 user-jwt）：
```bash
# 列表
curl http://api-gateway:3000/v1/admin/bootstrap-tokens \
  -H "Authorization: Bearer <user-jwt>"

# 轮换（给旧 token 5 分钟宽限期）
curl -X POST http://api-gateway:3000/v1/admin/bootstrap-tokens/iam-service/rotate \
  -H "Authorization: Bearer <user-jwt>" \
  -H "Content-Type: application/json" \
  -d '{"grace_period_sec": 300}'
```

> ⚠️ 列表 / 查询**不返回明文 token**（当前 `token_hash` 列存的就是明文，DTO 刻意不带该字段）。create / rotate 的响应里明文**只出现那一次**，DB 里没有第二份——调用方需立刻保存。

**生产**：用 secret manager（Vault、K8s Secret）注入真实随机值，**不要提交真实 token**。

## Key Components

| Component | Location | Role |
|---|---|---|
| `libs/idevance_common-jwt` | JWKSCache, verify_token, sign_token, ServiceJwtCache | Crypto primitives |
| `libs/jwt-ctx` | Principal::from_token (async, verify) | Extractor for Axum |
| `libs/idevance_authz` | verify_aud_principal_middleware | Route-level aud gate |
| `token-service` | POST /tokens/service-jwt | Minting endpoint |
| Each service main.rs | JWKS + ServiceJwtCache at startup | Cold-start init |

## Env Vars (per service)

| Var | Required | Default | Description |
|---|---|---|---|
| `SERVICE_BOOTSTRAP_TOKEN` | Yes (except token-service) | — | Pre-shared secret for /tokens/service-jwt |
| `JWKS_URL` | No | `http://token-service:8082/.well-known/jwks.json` | JWKS endpoint |
| `TOKEN_SERVICE_URL` | No | `http://token-service:8082` | token-service base URL |
| `TENANT_ID` | No | `1` | Default tenant for service-jwt claims |
| `SERVICE_BOOTSTRAP_FILE` | token-service only | 未设置（fail-closed 拒绝启动） | JSON seed 文件路径（`{"services":[{"owner","token"}]}`）；落库 SHA-256 摘要 |
| `SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT` | token-service only | `false` | `true` = 显式允许内置 dev 默认值（仅 dev） |

## Error Handling

| Scenario | HTTP Status | Behavior |
|---|---|---|
| Missing Authorization header | 401 | Principal extractor rejects |
| Invalid signature | 401 | verify_token returns SignatureInvalid |
| Expired JWT | 401 | verify_token returns Expired |
| Wrong audience | 401 | verify_aud middleware rejects |
| JWKS unreachable at startup | panic | Service cannot start without verification keys |
| Service-jwt refresh failure | retry w/ backoff | 1s/2s/4s/.../60s cap |

## Adding a New Internal Endpoint

1. Add route to service's router
2. Wrap with `verify_aud_principal_middleware::<AppState>("<service-name>")`
3. Handler uses `Principal` extractor for identity
4. Outbound calls inject `Authorization: Bearer <service-jwt>` via `ServiceJwtCache::get("<target>")`

```rust
let internal = internal_routes::routes(state.clone())
    .layer(axum::middleware::from_fn_with_state(
        state.clone(),
        verify_aud_principal_middleware::<AppState>("my-service"),
    ));
```
