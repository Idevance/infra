# WP-IAM-SECURITY-01 — 分阶段安全修复实施计划（FIX-A ~ FIX-E）

- **基线 SHA**：`282ac96085a24df871bc7a0268e630644c2a6a1b`（`github/main`）
- **分支与 PR 策略**：
  - 所有 PR 均直接以 `github/main` 为 base 创建独立分支与独立 worktree（确保每个 PR 完整触发 `.github/workflows/` 中全部 `on: pull_request: branches: [main]` CI 任务，且 HEAD SHA 与 CI SHA 一一对应）。
  - 严禁修改 `main`、严禁自动合并 PR、严禁强制推送或删除现有测试。
  - 每个 FIX 阶段按仓内规范在同周期附设计 spec（`docs/superpowers/specs/2026-12-02-wp-iam-security-fix-*.md`）、实施报告（`docs/security/WP-IAM-SECURITY-01/FIX-*-REPORT.md`）、安全负向测试、MySQL + PostgreSQL 双库验证，以及全部门禁校验。

---

## 阶段总览与映射

| 阶段 | 分支名 | 覆盖审计项 | 核心改动模块 | 对应必测负向场景（任务 §5） |
| --- | --- | --- | --- | --- |
| **Audit** | `audit/wp-iam-security-01` | 全部 12 项审计取证 | `docs/security/WP-IAM-SECURITY-01/` | — |
| **FIX-A** | `fix/wp-iam-security-fix-a-rbac-boundary` | P0-1, P0-2（含跨租户角色/组织/全局权限表） | `api-gateway` 路由、`iam-service` routes/services | #1 未认证创建租户、#2 普通用户创建 `platform_admin`、#3 租户管理员自授平台权限、#13 跨租户角色修改 |
| **FIX-B** | `fix/wp-iam-security-fix-b-session-cache` | P0-3, P0-4（含 `perm_epoch` 缓存与 fail-closed） | `iam-service` auth/sessions、`api-gateway` `perm_epoch_cache`/middleware/`perm_consumer` | #4 用户撤销其他用户 Session、#5 不同用户 ID 缓存键碰撞 |
| **FIX-C** | `fix/wp-iam-security-fix-c-token-security` | P0-5, P0-8（含 Refresh 原子轮换与 fail-closed） | `token-service` refresh/revoke/store、`api-gateway` middleware/token route、`libs/common-jwt`、`libs/jwt-ctx` | #6 Refresh 调业务 API、#7 Access 调 Refresh API、#8 Service JWT 调用户 Refresh API、#9 复用旧 Refresh、#10 Redis/DB 不可用重放检测失败、#17 撤销后访问业务接口 |
| **FIX-D** | `fix/wp-iam-security-fix-d-perms-integrity` | P0-6, P0-7（含禁用/删除用户失效） | `iam-service` MySQL/PG V013 迁移、`auth_svc`、`user_svc`、`self_service`、`internal_membership` | #11 禁用角色后重登、#12 禁用权限后重登、禁用/删除用户失效、70 契约码双库播种一致性 |
| **FIX-E** | `fix/wp-iam-security-fix-e-aud-jwks-spec` | P1-1, P1-2, P1-3, P1-4（Audience / allowlist / JWKS / IAM Refresh 轮换 / 改密撤销 / `check-spec.js`） | `libs/common-jwt`、`token-service`、`iam-service`、`api-gateway`、`prue_backend`、`notification-service`、`contracts/error-codes.yaml`、`scripts/check-spec.js` | #14 错误 Audience 调用服务、#15 非授权服务轮换签名密钥、#16 未知 `kid` 触发 JWKS 刷新、IAM Refresh 轮换与重放、改密撤销全会话、`check-spec.js` 负向拦截 |

---

## 各阶段详细设计要点

### FIX-A：IAM 权限边界（P0-1 / P0-2）

1. **封闭匿名租户注册（P0-1）**：
   - `services/api-gateway/config/routes/iam.router.toml`：删除 `/v1/iam/tenants` 的 `public = true`。
   - `services/iam-service/src/routes/tenants.rs`：`register_tenant` 必须提取 `Principal`，强制校验 `principal.cross_tenant && principal.has_permission(perms::IAM_TENANT_CREATE)`（未认证 401，非平台管理员或无权限 403）。
2. **新租户管理员权限最小化（P0-1）**：
   - 定义显式平台专属权限前缀/清单（`IAM_TENANT_*`、`IAM_PERM_*`、`TOKEN_*`、`SYS_*`、`AUD_LOG_EXPORT`、`CFG_CONFIG_REVEAL`），`TenantService::register` 为新租户 `tenant_admin` 授予权限时**严格排除平台专属权限**，仅授予租户级业务权限。
3. **保留角色保护与 `platform_admin` 提权封堵（P0-1）**：
   - 定义保留角色码 `RESERVED_ROLE_CODES = ["platform_admin", "tenant_admin"]`：
     - `RoleService::create` 拒绝创建任何保留角色码（返回 `IamError::PermissionDenied` / 403 或 400）。
     - `RoleService::update` / `RoleService::delete` 禁止禁用、改码或删除保留角色（`platform_admin`、`tenant_admin`）。
     - `RoleService::assign_permissions`：非平台管理员不得给任何角色授予平台级权限（含 `TOKEN_*`、`IAM_TENANT_*`、`IAM_PERM_*`、`SYS_*`），且禁止普通租户管理员修改保留的 `platform_admin` 角色。
     - `RoleService::assign_user_roles` 与 `UserService::create`：严格校验全部 `role_ids` 均属于当前租户且状态为 `active` 未删除；非平台管理员禁止分配 `platform_admin` 角色。
   - `AuthService::get_user_roles` 强制加上 `AND r.tenant_id = ?`；签发 `ct=true` 仅当 `user.tenant_id == 1` 且用户持有 `tenant_id == 1` 下的 `platform_admin` 有效角色。
4. **IAM 全部 33 个管理端点强制 RBAC（P0-2）**：
   - 新增统一鉴权辅助函数（`require_permission(&principal, perm)` / `require_platform_admin(&principal)`），默认 fail-closed 返回 `403 Forbidden`。
   - 映射表：
     - 用户管理：`GET /iam/users*` → `IAM_USER_READ`；`POST /iam/users` → `IAM_USER_CREATE`；`PUT /iam/users/{id}` → `IAM_USER_UPDATE`；`DELETE /iam/users/{id}` → `IAM_USER_DELETE`；`PUT /iam/users/{id}/roles` → `IAM_ROLE_UPDATE`（或 `IAM_PERM_ASSIGN`；统一要求 `IAM_PERM_ASSIGN` 或 `IAM_ROLE_UPDATE` 并在 spec 明确）。
     - 角色管理：`GET /iam/roles*` → `IAM_ROLE_READ`；`POST /iam/roles` → `IAM_ROLE_CREATE`；`PUT /iam/roles/{id}` → `IAM_ROLE_UPDATE`；`DELETE /iam/roles/{id}` → `IAM_ROLE_DELETE`；`PUT /iam/roles/{id}/permissions` → `IAM_PERM_ASSIGN`。
     - 权限管理（全局字典）：`GET /iam/permissions*` 强制提取 `Principal` 并校验 `IAM_PERM_READ`；`POST/PUT/DELETE /iam/permissions*` 强制要求 `principal.cross_tenant`（平台管理员）+ `IAM_PERM_ASSIGN`。
     - 组织管理：`GET /iam/org-units*` → `IAM_ORG_READ`；`POST /iam/org-units` → `IAM_ORG_CREATE`；`PUT /iam/org-units/{id}` & `PUT /iam/org-units/{id}/users` → `IAM_ORG_UPDATE`；`DELETE /iam/org-units/{id}` → `IAM_ORG_DELETE`。
   - 同步修复 `OrgService::assign_users`（校验 `user_ids` 全属当前租户）与 `OrgService::update`（校验新 `parent_id` 属当前租户）。

### FIX-B：Session 撤销绑定与权限缓存修复（P0-3 / P0-4）

1. **Session 撤销归属绑定（P0-3）**：
   - `routes/auth.rs::revoke_session` 将 `principal.user_id` 与 `principal.tenant_id` 传入 `AuthService::revoke_session`。
   - SQL 按 `id = ? AND user_id = ?` 且校验用户所属 `tenant_id = ?`（如 `AND EXISTS (SELECT 1 FROM iam_users u WHERE u.id = iam_refresh_tokens.user_id AND u.tenant_id = ?)`），若 `rows_affected == 0` 返回 `403 Forbidden`（或会话存在但非本人返回 403，不存在返回 404——安全上对跨用户明确拒绝 403/404，不返 204）。
2. **`PermEpochCache` 无碰撞键与可靠失效（P0-4）**：
   - `services/api-gateway/src/perm_epoch_cache.rs`：将 `HashMap<u64, ...>` 改为 `HashMap<String, (Instant, Option<i64>)>`，直接以真实 `claims.sub`（或 `format!("{}:{}", tid, sub)`）为键，彻底消除 Key-0 碰撞；增加容量上限保护（如 100_000，超限时先清过期再淘汰）。
   - `services/api-gateway/src/middleware/mod.rs`：
     - 移除 `claims.sub.parse::<u64>().unwrap_or(0u64)`。
     - Redis `get_perm_epoch` 返回 `Err` 时：**不写入负缓存**，且采用 fail-closed（返回 `503 Service Unavailable`，记录告警），不让 Redis 故障绕过权限撤销。
   - `services/api-gateway/src/perm_consumer.rs`：收到 `iam.permission.changed` 写入 Redis 后，同步更新/失效 `AppState.perm_epoch_cache` 对应 `user_id` 条目，消除 5s 滞后窗口；同时改为持久化/非静默丢失消费策略或在重连后清空本地 `perm_epoch_cache` 强制回源。

### FIX-C：Token 类型隔离、原子防重放与有效撤销链（P0-5 / P0-8）

1. **严格 Token 类型隔离（P0-5）**：
   - `libs/common-jwt/src/verify.rs` / `services/api-gateway/src/middleware/mod.rs`：
     - Gateway 保护路由仅接受用户访问令牌（`scope == "access"` 且 `purpose != "service"`）；显式拒绝 `scope == "refresh"`、`scope == "resource"` 及 `purpose == "service"`（返回 401 `"invalid token type"`）。
     - `libs/jwt-ctx/src/principal.rs`：新增 `token_scope` / `token_purpose` 字段解析；`Principal::from_request_parts` 显式拒绝 `scope == "refresh"`（Refresh Token 绝不能通过 `Principal` 访问任何下游业务接口）。
   - `services/token-service/src/routes/refresh.rs`：
     - `decode_refresh_token_multi` 强制要求 `scope == "refresh"`、拒绝 `purpose == "service"`、要求 `jti` 非空；Access Token 与 Service JWT 提交到 `/tokens/refresh` 全部返回 401。
     - 补齐 `client.status == "active"`、未过期、`grant_types` 包含 `refresh_token` 校验。
2. **原子 Refresh 轮换与 fail-closed 重放保护（P0-5）**：
   - `TokenStore` 新增原子抢占方法 `try_mark_refresh_jti(jti, expires_at) -> Result<bool, StoreError>`：直接 `INSERT INTO token_refresh_markers (jti, expires_at) VALUES (?, ?)`，命中主键唯一约束冲突返回 `Ok(false)`（重放！），首次插入成功返回 `Ok(true)`，其他 DB 错误返回 `Err(e)`。
   - `routes/refresh.rs` 同步检查 `is_jti_revoked`（DB 错即 503 fail-closed）；调用 `try_mark_refresh_jti` 返回 `Ok(false)` → 401 重放拒绝；返回 `Err` → 503 **fail-closed**（彻底消除 `unwrap_or(false)` 和 `let _ =`）。
3. **关闭公开撤销接口并打通生产撤销链（P0-8）**：
   - `services/api-gateway/config/routes/token.router.toml`：去除 `/v1/tokens/revoke` 的 `public = true`。
   - `services/token-service/src/routes/revoke.rs`：要求有效认证（合法 JWT 且仅允许撤销本人 `jti` 或具备管理员权限/受信任 `aud=token-service` 服务，拒绝匿名与跨用户撤销）。
   - `token-service` 接入与 Gateway/IAM 共享的 Redis 黑名单写入（`TokenBlacklistService`）：撤销时同时写入 DB `token_revoked_jtis` 与 Redis `{prefix}blacklist:{jti}`（按 `expires_at` 计算 TTL）；若 Redis 写入失败则报错返回 503，绝不静默成功。
   - `api-gateway/src/middleware/mod.rs`：Redis 黑名单查询出错改为 **fail-closed**（返回 `503 Service Unavailable`），彻底堵住“Redis 不可用即撤销失效”的绕过面。

### FIX-D：70 权限码双库播种与失效授权过滤（P0-6 / P0-7）

1. **70 契约权限码完整双库播种（P0-6）**：
   - 新增 `services/iam-service/migrations/mysql/V013__seed_contract_permissions.sql` 与 `services/iam-service/migrations/postgres/V013__seed_contract_permissions.sql`（双方言完全一致、幂等 `INSERT IGNORE` / `ON CONFLICT (code) DO NOTHING`）。
   - 播种全部 70 个契约权限码；将全部 70 码绑定到 `role-platform-admin-seed`；将租户级权限码（排除 `IAM_TENANT_*`、`IAM_PERM_*`、`TOKEN_*`、`SYS_*`、`AUD_LOG_EXPORT`、`CFG_CONFIG_REVEAL`）绑定到 `role-tenant-admin-seed`。
   - 增加自动化测试验证：迁移后 MySQL 与 PostgreSQL 中 `iam_permissions` 均完整包含 `contracts/permissions.yaml` 全部 70 个权限码。
2. **禁用/删除角色与禁用权限过滤（P0-7）**：
   - `AuthService::get_user_roles`：强制 `r.status = 'active' AND r.deleted_at IS NULL AND r.tenant_id = ?`。
   - `AuthService::get_user_permissions`：JOIN `iam_roles r ON ur.role_id = r.id`，强制 `r.status = 'active' AND r.deleted_at IS NULL AND r.tenant_id = ? AND p.status = 'enabled' AND p.deleted_at IS NULL`。
   - `UserService::get_claims`：roles 增加 `AND r.status = 'active'`；permissions 增加 `DISTINCT` + `AND r.status = 'active' AND r.deleted_at IS NULL AND p.status = 'enabled'`；且先校验目标用户 `u.status = 'active' AND u.deleted_at IS NULL`。
   - `internal_membership` 同步过滤禁用/软删角色。
3. **禁用/删除用户会话与权限即时失效（P0-7 / P1-4 关联）**：
   - `UserService::update`（状态变更为 `disabled`/`locked`）与 `UserService::delete`：在事务内撤销该用户全部 `iam_refresh_tokens`、写入 `iam.permission.changed` outbox，提交后立即调用 `stamp_perm_epochs`。
   - `SelfService::accept_invitation`：增加 `user.status.is_active()` 检查。

### FIX-E：Audience 隔离、Token Admin Allowlist、JWKS 即时刷新、IAM Refresh/改密与 `check-spec.js`（P1-1 ~ P1-4）

1. **Audience 隔离与标准 Claims 强化（P1-1）**：
   - `libs/common-jwt/src/verify.rs`：启用 `validation.validate_nbf = true`；支持可选 `expected_iss`。
   - `token-service/src/issuer.rs`：`issue_access_token` 统一写入 `aud = "coder-micro-services"`。
   - `token-service/src/routes/service_jwt.rs`：`req.ct == true` 仅允许显式授权的跨租户服务（默认拒绝非白名单服务声明 `ct=true`）。
   - `api-gateway` 与业务服务用户面（`iam-service`、`notification-service`、`prue_backend`）：强制校验 `aud = "coder-micro-services"`（拒绝指向其他服务的 `service-jwt`）。
2. **Token Service 高危管理接口调用方 Allowlist（P1-2）**：
   - `/admin/keys*`：`TOKEN_SERVICE_KEY_ADMINS`（空=fail-closed）。
   - `/tokens/user-jwt`：`TOKEN_SERVICE_USER_JWT_CALLERS`（默认 `["iam-service"]`）。
   - `/admin/oauth-clients*`、`/api-keys`、`/tokens/resource`：`TOKEN_SERVICE_ADMIN_CALLERS`（空=fail-closed）。
   - `/internal/bootstrap/*`：`TOKEN_SERVICE_BOOTSTRAP_CALLERS`（默认 `["iam-service"]`）。
3. **JWKS 未知 `kid` 带冷却/单飞即时刷新（P1-3）**：
   - `libs/common-jwt/src/cache.rs`：将 `try_read()` 改为异步 `read().await`；新增 `get_or_refresh(&self, kid: &str)`（单飞互斥锁 + 冷却窗口 `min_refresh_interval`，默认 5s，测试可配 0/自定义）。
   - `libs/common-jwt/src/verify.rs`：改用 `cache.get_or_refresh(kid).await`。
4. **IAM Refresh 原子轮换/重放检测与改密撤销会话（P1-4）**：
   - `iam-service/src/service/auth_svc.rs::refresh`：原子 `UPDATE iam_refresh_tokens SET revoked = TRUE, revoked_at = NOW() WHERE id = ? AND revoked = FALSE`；`rows_affected == 0` 触发重放检测（撤销该用户全部会话 + 刷 `perm_epoch` + 401）；成功则签发全新 refresh token 落库并返回新值。
   - `iam-service/src/routes/auth.rs::change_password` 补上 `req.validate()`；`AuthService::change_password` 撤销全部 `iam_refresh_tokens`、写 `iam.permission.changed` outbox 并刷 `perm_epoch`；`SelfService::reset_password` 补刷 `perm_epoch`。
5. **修复 `scripts/check-spec.js` 与 `contracts/error-codes.yaml`（P1-4）**：
   - 补齐 `contracts/error-codes.yaml:174-185` 缺失的 6 个 `PM_*` error code 键，运行 `node scripts/contracts-gen.js` 修复被污染的 `libs/common-error/src/codes.rs` 和 `packages/contracts/src/error-codes.ts`（同时将 `gen-rust.js`/`gen-ts.js`/`gen-rust-perms.js` 升级为 `js-yaml` 解析避免静默覆盖）。
   - 重写 `scripts/check-spec.js` 中 `validatePermissionsYaml`、`validateErrorCodesYaml` 与 `validateOpenApiSpec`：用 `js-yaml` 解析、严格校验缩进键与重复键、断言非空计数、仅对合法 HTTP method 检查 `operationId`、增加单元测试验证拦截非法契约。

---

## 合并顺序建议（供审阅人参考）

5 个 PR 均独立基于 `main`、独立过 CI；人工审阅合并时推荐顺序：**Audit → FIX-D → FIX-A → FIX-B → FIX-C → FIX-E**（先合 FIX-D 可确保 FIX-A 启用严格 RBAC 时数据库中已有完整 70 个权限码种子）。
