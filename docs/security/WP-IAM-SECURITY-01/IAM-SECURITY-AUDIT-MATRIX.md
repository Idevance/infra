# WP-IAM-SECURITY-01 — IAM Security Audit Matrix

- **基线 SHA**：`282ac96085a24df871bc7a0268e630644c2a6a1b`（`github/main`）
- **核验范围**：IAM-P0-1 ～ IAM-P0-8、IAM-P1-1 ～ IAM-P1-4（共 12 项）

---

## 总表

| ID | 原始发现 | 结论 | 风险级别 | 修复阶段 |
| --- | --- | --- | --- | --- |
| IAM-P0-1 | 未认证租户注册、租户管理员全权限授予及 `platform_admin` 提权链 | CONFIRMED | Critical | FIX-A |
| IAM-P0-2 | IAM 管理路由缺少 RBAC 授权 | CONFIRMED | Critical | FIX-A |
| IAM-P0-3 | Session 撤销 IDOR | CONFIRMED | Critical | FIX-B |
| IAM-P0-4 | `PermEpochCache` 用户 ID 转换造成 Key-0 碰撞 | CONFIRMED | Critical | FIX-B |
| IAM-P0-5 | Access / Refresh / Service Token 类型混淆及 Refresh 重放保护缺陷 | CONFIRMED | Critical | FIX-C |
| IAM-P0-6 | 70 个契约权限码未正确播种数据库 | CONFIRMED | Critical | FIX-D |
| IAM-P0-7 | 禁用角色、删除角色及禁用权限进入 JWT | CONFIRMED | Critical | FIX-D |
| IAM-P0-8 | 公开 Token 撤销接口及撤销机制失效 | CONFIRMED | Critical | FIX-C |
| IAM-P1-1 | Audience 隔离不足 | CONFIRMED | High | FIX-E |
| IAM-P1-2 | Token Service 高危管理接口缺少调用方 allowlist | CONFIRMED | High | FIX-E |
| IAM-P1-3 | JWKS 密钥轮换后未知 `kid` 无即时刷新 | CONFIRMED | High | FIX-E |
| IAM-P1-4 | Refresh 轮换/重放、改密撤销会话、禁用用户失效及 `check-spec.js` 空过 | CONFIRMED | High | FIX-C / D / E |

---

## 逐项完整审计矩阵

### IAM-P0-1：未认证租户注册、租户管理员全权限授予及 `platform_admin` 提权链

- **原始发现**：未认证租户注册、租户管理员全权限授予及 `platform_admin` 提权链。
- **实际源码位置**：
  - `services/api-gateway/config/routes/iam.router.toml:1-5`（`public = true`）
  - `services/iam-service/src/routes/tenants.rs:18, 33-48`
  - `services/iam-service/src/service/tenant_svc.rs:20-226`（全权限 SQL：`78-84` MySQL / `168-174` PG）
  - `services/iam-service/src/service/role_svc.rs:37-60`（无保留角色名检查）
  - `services/iam-service/src/service/user_svc.rs:102, 176-181, 234-239`（跨租户直插 `role_ids`）
  - `services/iam-service/src/service/auth_svc.rs:206, 293, 419-428`（仅凭字符串 `"platform_admin"` 置 `ct=true`；`get_user_roles` 无 `r.tenant_id` 过滤）
  - `services/iam-service/src/service/user_svc.rs:815`（`get_claims` 同上）
  - `libs/jwt-ctx/src/scope.rs:25-30`、`libs/common-db/src/scope.rs:39-47, 63-71`
- **调用链**：
  `POST /v1/iam/tenants` → Gateway (`public=true`, 跳过 `auth_middleware`) → `iam-service::routes::tenants::register_tenant` → `TenantService::register`（事务建租户/用户/`tenant_admin` 角色 + 授予全表 enabled 权限）→ `POST /v1/iam/auth/login` → 路径 A：`POST /v1/iam/roles` 创建 `code="platform_admin"` → `PUT /v1/iam/users/{id}/roles` → 重新登录拿 `ct=true`；路径 B：`POST /v1/iam/users` 带 `role_ids=["role-platform-admin-seed"]` → 新用户登录拿 `ct=true`。
- **认证检查**：`/v1/iam/tenants` 完全匿名，未声明 `Principal`。
- **授权检查**：未校验 `IAM_TENANT_CREATE`（虽已在 `contracts/permissions.yaml` 定义）；`RoleService::create` 未保护保留角色码。
- **租户隔离检查**：击穿。非 1 租户可自建 `platform_admin` 或绑定租户 1 种子角色，获取 `TenantScope::CrossTenant` 跨越所有租户边界。
- **数据库约束**：`iam_roles` 唯一约束为 `uk_tenant_role_code (tenant_id, code)`（MySQL/PG V004），不阻止非 1 租户创建 `code='platform_admin'`；`iam_user_roles` 外键不限制同租户。
- **JWT Claims 生成与消费链**：`auth_svc.rs:206/293`、`user_svc.rs:815` 仅判断 `roles.contains("platform_admin")` 即在 `token-service::issue_user_jwt` 写入 `ct: true`；下游 `TenantScope::from_request_parts` 无条件信任 `ct: true` 转为 `CrossTenant`。
- **实际利用条件**：零前置条件（仅需网络可达 API Gateway）。
- **现有测试覆盖**：`tenant_register_test.rs:322-325` 反而强制断言新租户管理员拥有全表 enabled 权限；无未认证拦截或 `platform_admin` 提权负向测试。
- **最终结论**：**CONFIRMED**
- **风险级别**：Critical (P0)
- **建议修复方式**：
  1. 移除 `/v1/iam/tenants` 的 `public = true`，要求有效 `Principal` 且持有 `IAM_TENANT_CREATE`（且仅平台管理员/受信任 bootstrap 流程可调用）。
  2. 新租户 `tenant_admin` 仅授予**租户级白名单权限**，严格排除平台级权限（`IAM_TENANT_*`、`IAM_PERM_*`、`TOKEN_*`、`SYS_*`、`AUD_LOG_EXPORT` 等）。
  3. 保留角色码保护（禁止通过普通 API 创建/修改/删除 `platform_admin`、`tenant_admin`；仅 `tenant_id == 1` 的受信任初始化角色 `role-platform-admin-seed` 才允许产生 `ct=true`）。
  4. `UserService::create` 与 `AuthService::get_user_roles` 严格按同租户过滤角色。

---

### IAM-P0-2：IAM 管理路由缺少 RBAC 授权

- **原始发现**：IAM 管理路由缺少 RBAC 授权。
- **实际源码位置**：
  - `services/iam-service/src/routes/users.rs:18-28, 100-277`
  - `services/iam-service/src/routes/roles.rs:18-29, 40-293`
  - `services/iam-service/src/routes/permissions.rs:16-29, 39-177`
  - `services/iam-service/src/routes/org_units.rs:13-24, 34-208`
  - `services/iam-service/src/service/org_svc.rs:232-270, 426-512`（跨租户 `parent_id`/`user_ids`）
- **调用链**：
  `HTTP Request` → Gateway `auth_middleware`（只验签+黑名单+`perm_epoch`，不做 RBAC）→ `iam-service` 路由 handler（取 `TenantScope`/`Principal`，甚至 `GET /iam/permissions*` 无任何认证提取器）→ Service 直接写 DB。
- **认证检查**：31 个端点校验 JWT 认证；`GET /iam/permissions` 与 `GET /iam/permissions/{id}` 在 IAM 侧未声明 `Principal`（内网直连可匿名访问）。
- **授权检查**：全 `iam-service/src/` 中 `has_permission` / `has_role` / `digua_authz::perms` 调用次数 = **0**；33 个管理端点均无 RBAC 授权检查。
- **租户隔离检查**：`permissions` 为无 `tenant_id` 全局表，任意租户用户可增改删全平台权限；`OrgService::assign_users` 与 `OrgService::update(parent_id)` 允许跨租户引用；`UserService::create` 允许跨租户 `role_ids`。
- **数据库约束**：`iam_permissions` 无 `tenant_id`；`iam_user_org_units` / `iam_org_units.parent_id` 外键不校验同租户。
- **JWT Claims 生成与消费链**：JWT 中携带 `permissions: Vec<String>`，`libs/jwt-ctx::Principal::has_permission` 已实现但 IAM 从未调用。
- **实际利用条件**：任意零权限普通登录账号。
- **现有测试覆盖**：无任何 403 Forbidden RBAC 负向 HTTP 测试。
- **最终结论**：**CONFIRMED**
- **风险级别**：Critical (P0)
- **建议修复方式**：
  1. 为所有 33 个管理端点强制提取 `Principal` 并按 `digua_authz::perms::perms::*` 校验明确权限码（默认 fail-closed，缺失权限返回 403）。
  2. 全局权限表写操作（`POST/PUT/DELETE /iam/permissions*`）限制为 `platform_admin`（`cross_tenant`）+ 平台管理权限；读操作要求认证 + `IAM_PERM_READ`。
  3. 同步封堵 `UserService::create`、`OrgService::assign_users`、`OrgService::update(parent_id)` 的跨租户引用漏洞。

---

### IAM-P0-3：Session 撤销 IDOR

- **原始发现**：Session 撤销 IDOR。
- **实际源码位置**：
  - `services/iam-service/src/routes/auth.rs:30, 194-206`
  - `services/iam-service/src/service/auth_svc.rs:362-370`
  - `services/api-gateway/config/routes/auth.router.toml:43-46`
- **调用链**：
  `DELETE /v1/iam/auth/sessions/{session_id}` → Gateway `auth_middleware` → `routes/auth.rs::revoke_session`（`let _ = principal;`）→ `AuthService::revoke_session(&session_id)` → `UPDATE iam_refresh_tokens SET revoked = TRUE, revoked_at = NOW() WHERE id = ?`。
- **认证检查**：校验调用者持有任意有效 JWT，但立即丢弃 `principal`。
- **授权检查**：无本人归属校验，无管理员权限校验。
- **租户隔离检查**：击穿。`iam_refresh_tokens` 无 `tenant_id` 列，SQL 不联表校验 `user_id` 和 `tenant_id`，可跨用户、跨租户撤销任意会话。
- **数据库约束**：`iam_refresh_tokens(id PK, user_id FK → iam_users.id)`（MySQL/PG V001）。
- **JWT Claims 生成与消费链**：`Principal.user_id` 和 `Principal.tenant_id` 已从 JWT 解出但被显式忽略。
- **实际利用条件**：任意合法登录用户 + 目标 `session_id`。
- **现有测试覆盖**：零测试（无正向、无负向）。
- **最终结论**：**CONFIRMED**
- **风险级别**：Critical (P0)
- **建议修复方式**：
  `revoke_session` 强制绑定 `(session_id, principal.user_id, principal.tenant_id)`（SQL `JOIN iam_users` 或子查询校验 `user_id = ? AND tenant_id = ?`），未命中本人会话返回 403/404（不静默 204），并增加跨用户与跨租户负向集成测试。

---

### IAM-P0-4：`PermEpochCache` 用户 ID 转换造成 Key-0 碰撞

- **原始发现**：`PermEpochCache` 用户 ID 转换造成 Key-0 碰撞。
- **实际源码位置**：
  - `services/api-gateway/src/middleware/mod.rs:296-318`
  - `services/api-gateway/src/perm_epoch_cache.rs:5-34`
  - `services/api-gateway/src/perm_consumer.rs:17-78`
  - `services/iam-service/src/service/user_svc.rs:94`（`nanoid!()` 用户 ID）
- **调用链**：
  `Request → api-gateway auth_middleware → claims.sub.parse::<u64>().unwrap_or(0u64) → PermEpochCache<u64> (TTL 5s) → Redis get_perm_epoch(&claims.sub) → perm_epoch::is_revoked(epoch, claims.iat)`。
- **认证检查**：位于 JWT 验签之后、转发下游之前的权限实时失效检查阶段。
- **授权检查**：负责强迫权限已变更用户的旧 JWT 立即 401 失效。
- **租户隔离检查**：击穿。跨租户、跨用户的所有非数字 `sub`（nanoid / UUID / service 名）全部映射到同一个键 `0u64`，造成不同租户用户间缓存互相污染。
- **数据库约束**：`iam_users.id` 为 `VARCHAR(64)` nanoid（MySQL/PG V001），非整数。
- **JWT Claims 生成与消费链**：`sub` 为字符串用户 ID；Gateway 错转 `u64`；`perm_consumer` 更新 Redis 后未清除本地 `PermEpochCache`；Redis 查错 `.ok().flatten()` 还把 `None` 写进缓存 5s。
- **实际利用条件**：任何非数字 `sub`（生产环境 100% 满足）。被降权用户可在任意正常用户请求后 5s 内命中 `Key 0 = None` 绕过权限撤销；反之被降权用户触发 miss 写入 `Some(T)` 后 5s 内全站用户连坐 401。
- **现有测试覆盖**：`perm_epoch_cache.rs` 仅用硬编码数字 `1`/`999` 测单测；零 nanoid/字符串与 `auth_middleware` 测试。
- **最终结论**：**CONFIRMED**
- **风险级别**：Critical (P0)
- **建议修复方式**：
  1. `PermEpochCache` 键类型改为 `String`（或 `(tenant_id, user_id)` / 真实 `sub` 字符串，杜绝有损转换），设容量上限防止内存无界增长。
  2. Redis 查询失败时**绝不负缓存 `None`**，且对权限失效检查采用可配置/默认 fail-closed 策略（返回 503，避免 Redis 故障绕过权限撤销）。
  3. `perm_consumer` 写入 Redis 后立即同步更新/失效本实例 `PermEpochCache`；并将 `is_revoked` 精度/边界处理清楚（`iat <= e` 须谨慎或提升精度，见 FIX-B 设计）。

---

### IAM-P0-5：Access / Refresh / Service Token 类型混淆及 Refresh 重放保护缺陷

- **原始发现**：Access / Refresh / Service Token 类型混淆及 Refresh 重放保护缺陷。
- **实际源码位置**：
  - `services/token-service/src/issuer.rs:104-289`
  - `services/token-service/src/routes/service_jwt.rs:99-126`
  - `services/token-service/src/routes/refresh.rs:43-102, 135-236`
  - `services/token-service/src/store/mysql.rs:54-78`（PG 同构）
  - `services/api-gateway/src/middleware/mod.rs:265-277`
  - `libs/common-jwt/src/verify.rs:65-105`
  - `libs/jwt-ctx/src/principal.rs:110-170, 197-215`
- **调用链**：
  - 业务访问：`Client (Refresh Token 或 Service JWT) → api-gateway auth_middleware (不检 scope/purpose) → 下游 Principal (不检 scope/purpose)`。
  - 令牌刷新：`Client (Access Token 或 tid>0 的 Service JWT) → POST /v1/tokens/refresh → decode_refresh_token_multi (仅验签名/iss/exp/tid>0，不检 scope=="refresh") → 非原子 is_marked.unwrap_or(false) → let _ = mark_with_store → 签发新 Access+Refresh`。
- **认证检查**：共享 RS256 密钥但缺少令牌用途区分校验。
- **授权检查**：`/tokens/refresh` 还漏检 `client.status == "active"`、`client.expires_at`、`client.grant_types`。
- **租户隔离检查**：持有 `ct=true` 的 `service-jwt` 可经网关访问用户面接口（如 `prue_backend`、`iam-service`）获得 `CrossTenant`。
- **数据库约束**：`token_refresh_markers(jti PK, expires_at)` 虽有主键唯一约束，但 `mark_refresh_jti` 吞掉了 `is_duplicate_key` 并返回 `Ok(())`，未用于原子抢占。
- **JWT Claims 生成与消费链**：签发时写入 `scope` (`"access"`/`"refresh"`/`"resource"`) 或 `purpose` (`"service"`)，消费与刷新链均未强校验 `token_type`/`scope`。
- **实际利用条件**：持有任一 Refresh Token、Access Token 或 Service JWT 即可触发对应混淆攻击；并发或 DB 故障时可无限重放 Refresh Token。
- **现有测试覆盖**：零令牌类型混淆负向测试；零 Refresh DB 故障 fail-closed 与原子防重放测试。
- **最终结论**：**CONFIRMED**
- **风险级别**：Critical (P0)
- **建议修复方式**：
  1. 统一明确 `token_type` / `scope` / `purpose` 语义并在 Gateway、`jwt-ctx::Principal`、`verify_token` 中强制校验：业务 API 仅接受 `access` 用户令牌（内部服务路由接受对应 `aud` 的 `service` 令牌），显式拒绝 `refresh` 令牌访问业务 API，拒绝 `service` 令牌进入用户面与刷新流程。
  2. `/tokens/refresh` 强制校验 `scope == "refresh"`（且非 `purpose == "service"`）、非空 `jti`、`client.status == "active"`、未过期、`grant_types` 含 `refresh_token`。
  3. Refresh 重放保护改为单步原子抢占（`INSERT` 利用 PK 唯一约束返回 `bool consumed`，冲突即判定重放返回 401；DB 故障直接返回 503 **fail-closed**，绝不 `unwrap_or(false)` 或吞错）。

---

### IAM-P0-6：70 个契约权限码未正确播种数据库

- **原始发现**：70 个契约权限码未正确播种数据库。
- **实际源码位置**：
  - `contracts/permissions.yaml`（70 个权限码）
  - `libs/authz/src/perms.rs`（70 码一致）
  - `packages/contracts/src/permissions.ts`（70 码一致）
  - `services/iam-service/migrations/mysql/V001..V012` & `migrations/postgres/V001..V012`（仅 `V007` 插入契约外 1 条 `IAM_SYSTEM_READ`）
  - `services/iam-service/src/service/{tenant_svc,user_svc,bootstrap/*}.rs`（无动态播种）
- **调用链**：
  `Migration V001..V012 → iam_permissions (仅含 IAM_SYSTEM_READ) → AuthService::get_user_permissions → JWT permissions=["IAM_SYSTEM_READ"] → 下游 Principal::has_permission(70 契约码) 恒为 false`。
- **认证检查**：不适用。
- **授权检查**：直接导致严格 RBAC 在全新库下对管理员也 403，并迫使 `notification-service/src/auth.rs:10,24` 写 `|| self.is_admin()` 绕过权限码。
- **租户隔离检查**：新租户注册复制 `iam_permissions` 全表时缺乏“平台级 vs 租户级”权限区分。
- **数据库约束**：`iam_permissions(id PK, code UNIQUE)`（MySQL/PG V001）。
- **JWT Claims 生成与消费链**：JWT `permissions` 源自 `iam_permissions`，缺种子即全空/缺码。
- **实际利用条件**：任何全新部署环境 100% 触发。
- **现有测试覆盖**：无脚本或迁移测试校验 `contracts/permissions.yaml` 与 MySQL/PG 迁移种子集合一致。
- **最终结论**：**CONFIRMED**
- **风险级别**：Critical (P0)
- **建议修复方式**：
  1. 新增 MySQL 与 PostgreSQL 同步迁移 `V013__seed_contract_permissions.sql`，幂等播种全部 70 个契约权限码。
  2. 为 `role-platform-admin-seed` 绑定全部 70 个权限码；为 `role-tenant-admin-seed` 仅绑定租户级权限（排除平台级权限）。
  3. 增加契约与双库迁移种子一致性自动化测试/校验脚本。

---

### IAM-P0-7：禁用角色、删除角色及禁用权限进入 JWT

- **原始发现**：禁用角色、删除角色及禁用权限进入 JWT。
- **实际源码位置**：
  - `services/iam-service/src/service/auth_svc.rs:419-439`（`get_user_permissions` 未 JOIN `iam_roles`；`get_user_roles` 无 `r.tenant_id = ?`）
  - `services/iam-service/src/service/user_svc.rs:792-810`（`get_claims`：`roles` 缺 `r.status = 'active'`；`permissions` 缺 `r.status = 'active'`、`r.deleted_at IS NULL`、`p.status = 'enabled'` 及 `DISTINCT`）
  - `services/iam-service/src/service/role_svc.rs:299-369`（软删角色不清理 `iam_user_roles`/`iam_role_permissions`）
  - `services/iam-service/src/routes/internal_membership.rs:92-129`（同步未过滤禁用/已删角色）
- **调用链**：
  - 链 1：`POST /iam/auth/{login,refresh}` → `AuthService::get_user_permissions` → SQL 漏 JOIN `iam_roles` → 禁用/软删角色的权限进入 JWT。
  - 链 2：`POST /tokens/{access,refresh}` → `GET /internal/users/{id}/claims` → `UserService::get_claims` → SQL 漏 `r.status='active'` / `r.deleted_at IS NULL` / `p.status='enabled'` → 全部三类失效授权进入 JWT（甚至禁用 `platform_admin` 角色后仍签 `ct=true`）。
- **认证检查**：用户合法登录或刷新。
- **授权检查**：权限回收后重登/刷新依然拿回失效角色与权限，RBAC 撤销失效。
- **租户隔离检查**：`AuthService::get_user_roles` 缺 `AND r.tenant_id = ?`，配合跨租户 `iam_user_roles` 可跨租户读取角色。
- **数据库约束**：`iam_roles` 有 `status`/`deleted_at`，`iam_permissions` 有 `status`/`deleted_at`，但查询未全部加上有效态条件。
- **JWT Claims 生成与消费链**：错误 SQL 结果直接经 `token-service` 签名写入 JWT `roles`/`permissions`/`ct`。
- **实际利用条件**：管理员禁用或删除用户某角色/权限后，用户重登或刷新令牌。
- **现有测试覆盖**：`permission_changed_test.rs` 仅验证了发事件和写 `perm_epoch`，零测试验证重登/`get_claims` 后 JWT 内容不包含禁用/已删角色与禁用权限。
- **最终结论**：**CONFIRMED**
- **风险级别**：Critical (P0)
- **建议修复方式**：
  统一 `AuthService::get_user_roles`、`AuthService::get_user_permissions`、`UserService::get_claims`（及 `internal_membership`）的 SQL 有效态条件：`r.status = 'active' AND r.deleted_at IS NULL AND r.tenant_id = ?` 且 `p.status = 'enabled' AND p.deleted_at IS NULL` 并带 `DISTINCT`；同时校验 `u.status = 'active' AND u.deleted_at IS NULL`。

---

### IAM-P0-8：公开 Token 撤销接口及撤销机制失效

- **原始发现**：公开 Token 撤销接口及撤销机制失效。
- **实际源码位置**：
  - `services/api-gateway/config/routes/token.router.toml:13-17`（`/v1/tokens/revoke` 设为 `public = true`）
  - `services/token-service/src/main.rs:206-209`、`src/routes/revoke.rs:30-44`（无认证，只写 `token_revoked_jtis`）
  - `services/token-service/src/store/mysql.rs:28-53`（`is_jti_revoked` 生产调用次数 = 0）
  - `services/api-gateway/src/middleware/mod.rs:283-292`（仅查 Redis，错误 fail-open）
  - `services/iam-service/src/service/auth_svc.rs:344-357`（写 Redis 失败仅 `warn!` 吞错）
- **调用链**：
  - `POST /v1/tokens/revoke` → Gateway (`public=true`) → `token-service` (无认证) → 写 DB `token_revoked_jtis`。
  - 业务请求 → Gateway `auth_middleware` → 仅查 Redis `{prefix}blacklist:{jti}`（完全不读 `token_revoked_jtis`；Redis 异常 fail-open 返回 `false`）。
- **认证检查**：`/v1/tokens/revoke` 完全无认证，匿名可对任意 `jti` 灌库。
- **授权检查**：无所有权或管理权限校验。
- **租户隔离检查**：无租户校验，任意外部用户可提交任意租户 `jti`。
- **数据库约束**：`token_revoked_jtis(jti PK, expires_at)` 与网关 Redis 黑名单存储完全割裂。
- **JWT Claims 生成与消费链**：被 `/tokens/revoke` 撤销的 JWT 在网关与所有微服务中仍 100% 通过验签放行。
- **实际利用条件**：任何时候调用 `/v1/tokens/revoke` 撤销令牌均无效；Redis 短暂异常时连 IAM logout 撤销也失效。
- **现有测试覆盖**：仅有孤立的 store 单测与黑名单单测，零端到端“撤销 → 网关拒绝 401”测试。
- **最终结论**：**CONFIRMED**
- **风险级别**：Critical (P0)
- **建议修复方式**：
  1. 关闭 `/v1/tokens/revoke` 的公开暴露（去除 `public = true`，强制认证鉴权：仅允许合法 OAuth Client 凭证、或本人携带待撤销 token、或受信任内部服务 `aud=token-service` 且在 allowlist 内调用）。
  2. 打通撤销存储与生产验证链：`token-service` 撤销同时写入共享 Redis 黑名单（使用与 Gateway/IAM 统一契约 `TokenBlacklistService`）和 DB 持久化表（并在 `/tokens/refresh` 也检查 `is_jti_revoked`），写入 Redis 失败时不得静默成功（返回 503/错误）。
  3. Gateway 黑名单检查在 Redis 故障时改为 fail-closed（返回 503 Service Unavailable），防止靠打断 Redis 绕过撤销。

---

### IAM-P1-1：Audience 隔离不足

- **原始发现**：Audience 隔离不足。
- **实际源码位置**：
  - `libs/common-jwt/src/verify.rs:84-95`（`expected_aud=None` 关 `validate_aud`；缺 `iss`/`nbf` 校验）
  - `services/api-gateway/src/middleware/mod.rs:265`（传 `None`）
  - `libs/jwt-ctx/src/principal.rs:197-215`（传 `None`）
  - `services/iam-service/src/routes/mod.rs:28-55`、`services/notification-service/src/main.rs:141-151`、`services/prue_backend/src/routes/mod.rs:8-19`、`services/token-service/src/main.rs:231-300`
  - `services/token-service/src/issuer.rs:104-144`（`issue_access_token` 缺 `aud`）
  - `services/token-service/src/routes/service_jwt.rs:22-32, 100-112`（`req.tid`/`req.ct` 无校验）
- **调用链**：
  持有 `aud="file-service"` 的 `service-jwt` → 通过 Gateway（`expected_aud=None`）→ 访问 `iam-service` / `notification-service` / `prue_backend` 用户面路由（仅 `Principal`，`expected_aud=None`）→ 若含 `ct=true` 可直接通过 `prue_backend::require_menu_admin` 或 `TenantScope::CrossTenant`。
- **认证/授权/租户隔离**：缺失面向目标服务的 `aud` 强校验；`service-jwt` 签发允许调用方自由申报 `ct=true` 与任意 `tid`。
- **数据库约束**：`token_service_jwt_grants(caller_service, target_aud, status)` 仅约束 `(caller, aud)`，未约束 `allow_cross_tenant` 或默认禁止非授权服务签 `ct=true`。
- **JWT Claims 生成与消费链**：`issue_access_token` 未设 `aud`（导致无法与 `issue_user_jwt` 统一校验）；`verify_token` 未启 `validate_nbf`、未校验 `iss`。
- **实际利用条件**：拥有任一低权限服务间 grant 的服务（或泄露的任意 `service-jwt`）即可跨受众调用未校验 `aud` 的服务。
- **现有测试覆盖**：无跨受众拒绝的业务路由集成测试。
- **最终结论**：**CONFIRMED**
- **风险级别**：High (P1)
- **建议修复方式**：
  1. `issue_access_token` 统一签发 `aud = "coder-micro-services"`；Gateway 强制校验用户面 `aud = "coder-micro-services"`（拒绝 `purpose == "service"` 和错误 `aud`）。
  2. `verify_token` 启用 `validate_nbf = true`，支持可选 `expected_iss` 校验。
  3. 业务服务用户面路由显式校验用户令牌 `aud`（拒绝其他 `aud` 的 `service-jwt`）；`service-jwt` 签发对 `ct=true` 做严格白名单/拒绝默认（非授权服务不得自由申领 `ct=true`）。

---

### IAM-P1-2：Token Service 高危管理接口缺少调用方 allowlist

- **原始发现**：Token Service 高危管理接口缺少调用方 allowlist。
- **实际源码位置**：
  - `services/token-service/src/main.rs:231-300`
  - `services/token-service/src/routes/keys_admin.rs:287-302`（`/admin/keys*`）
  - `services/token-service/src/routes/admin.rs:333-353`（`/admin/oauth-clients*`）
  - `services/token-service/src/routes/api_key.rs:166-181`（`/api-keys`）
  - `services/token-service/src/routes/resource.rs:50-60`（`/tokens/resource`）
  - `services/token-service/src/routes/user_jwt.rs` / `main.rs:264-277`（`/tokens/user-jwt`）
  - `services/token-service/src/routes/bootstrap.rs` / `main.rs:293-300`（`/internal/bootstrap/*`）
- **调用链**：
  任何持有 `(caller, aud="token-service")` grant 的服务（如 `iam-service`）→ `verify_aud_principal_middleware("token-service")` 放行 → 直接调用 `/admin/keys/rotate`、`/admin/keys/{kid}` DELETE、`/admin/oauth-clients`、`/api-keys`、`/tokens/user-jwt`。
- **认证/授权检查**：有 `aud="token-service"` 验签，但与 `/admin/bootstrap-tokens*`、`/admin/service-jwt-grants*` 不同，上述 6 组高危管理/签发端点**没有任何调用方 `sub` allowlist**（fail-open 给所有 `aud=token-service` 调用方）。
- **租户隔离检查**：`/tokens/user-jwt` 与 `/api-keys` 可指定任意 `user_id`/`tid`/`ct=true`，一旦非 IAM 服务被授 `aud=token-service` 即获全平台伪造身份能力。
- **数据库约束**：`token_service_jwt_grants` 只到服务级 `aud`，不区分 endpoint 权限。
- **JWT Claims 生成与消费链**：`Principal.user_id` 即 service-jwt 的 `sub`（规范化后的 `canonical_owner`），可直接用于严格 allowlist 校验。
- **实际利用条件**：任何持有 `aud="token-service"` 的 service-jwt（如 `iam-service` 或未来任意新增授予 `token-service` 的调用方）。
- **现有测试覆盖**：仅 `bootstrap_token_admin_test` 与 `service_jwt_grant_admin_test` 测了 allowlist；`/admin/keys*`、`/tokens/user-jwt`、`/admin/oauth-clients*`、`/api-keys` 零 allowlist 负向测试。
- **最终结论**：**CONFIRMED**
- **风险级别**：High (P1)
- **建议修复方式**：
  为 `token-service` 高危管理/签发路由分组实施显式 fail-closed 调用方 `sub` allowlist：
  - `/tokens/user-jwt`：默认仅允许 `["iam-service"]`（可由 `TOKEN_SERVICE_USER_JWT_CALLERS` 配置）。
  - `/admin/keys*`：由 `TOKEN_SERVICE_KEY_ADMINS` 控制（未配置默认空集 fail-closed，与 `TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS` 保持一致）。
  - `/admin/oauth-clients*`、`/api-keys`、`/tokens/resource`、`/internal/bootstrap/*`：分别配置独立或受控 allowlist（`/internal/bootstrap/*` 默认仅 `["iam-service"]`；`/admin/oauth-clients*` 与 `/api-keys` 仅允许指定 admin caller 或带 RBAC 权限码的管理员）。

---

### IAM-P1-3：JWKS 密钥轮换后未知 `kid` 无即时刷新

- **原始发现**：JWKS 密钥轮换后未知 `kid` 无即时刷新。
- **实际源码位置**：
  - `libs/common-jwt/src/verify.rs:76-83`
  - `libs/common-jwt/src/cache.rs:32-40, 86-91, 124-155`
  - 全仓消费方：`services/{api-gateway,iam-service,audit-service,file-service,notification-service,prue_backend}/src/main.rs`（均配置 3600s 轮询）
- **调用链**：
  `POST /admin/keys/rotate` → `token-service` 立即启用新 `kid_new` 签发 JWT → 客户端携带 `kid_new` JWT 请求 Gateway / 业务服务 → `verify_token` 调 `cache.get("kid_new")` → miss → 直接返回 `Err(VerifyError::Malformed("unknown kid: ..."))` → 最长 3600s 内全站新令牌 401。且 `cache.rs:88` `try_read()` 在并发 `refresh()` 持写锁期间会导致已知 `kid` 也误报 `unknown kid`。
- **认证/授权/租户隔离**：影响全平台可用性与安全密钥轮换能力（不敢执行紧急密钥轮换）。
- **数据库约束**：不适用。
- **JWT Claims 生成与消费链**：新 `kid` 在 `token-service` JWKS 端点已立即公开，但下游 `JWKSCache` 不按需拉取。
- **实际利用条件**：任何密钥轮换操作立即触发（100% 复现）；且攻击者可用垃圾 `kid` 探测，故按需刷新必须带冷却时间（cooldown）+ 单飞（single-flight）防放大 DoS。
- **现有测试覆盖**：`libs/common-jwt/tests/verify_test.rs:109-129` 仅测未知 `kid` 报错；无按需刷新恢复与冷却防抖测试。
- **最终结论**：**CONFIRMED**
- **风险级别**：High (P1)
- **建议修复方式**：
  1. 修复 `JWKSCache::get` 的 `try_read()` 为异步 `.read().await`（消除写锁竞态误拒）。
  2. 为 `JWKSCache` 增加带最小冷却间隔（例如默认 5s–10s，可配置）+ 单飞锁（`tokio::sync::Mutex`）的 `get_or_refresh(kid)`：当本地 miss 且距上次刷新超过冷却期时，发起单次 JWKS 刷新后重试查找；冷却期内直接返回 miss（防止伪造随机 `kid` 触发 JWKS 刷新风暴 DoS）。
  3. `verify_token` 改用 `get_or_refresh(kid)`，全仓 6 服务自动获得安全即时刷新能力。

---

### IAM-P1-4：Refresh 轮换、重放检测、改密撤销会话、禁用用户权限失效及 `scripts/check-spec.js` 校验问题

- **原始发现**：Refresh 轮换、重放检测、改密撤销会话、禁用用户权限失效及 `scripts/check-spec.js` 校验问题。
- **实际源码位置**：
  - IAM Refresh 不轮换：`services/iam-service/src/service/auth_svc.rs:256-327`（L322 原样返回旧 token）
  - Token Service Refresh 非原子/fail-open：`services/token-service/src/routes/refresh.rs:167-175`
  - 改密不撤销会话/漏校验：`services/iam-service/src/routes/auth.rs:134-148`（漏 `req.validate()`）、`src/service/auth_svc.rs:383-417`、`src/service/self_service.rs:82`（未刷 `perm_epoch`）
  - 禁用/删用户不失效会话与权限：`services/iam-service/src/service/user_svc.rs:358-505`、`src/service/self_service.rs:133-143`
  - Gateway 事件消费丢失：`services/api-gateway/src/perm_consumer.rs:31-69`（`ephemeral` 无 DLX、不刷本地缓存）
  - 校验脚本空过：`scripts/check-spec.js:31, 38, 75, 82, 118-151, 196-204`；连带损坏文件：`contracts/error-codes.yaml:174-185`（污染 `libs/common-error/src/codes.rs:106` & `packages/contracts/src/error-codes.ts:107`）
- **调用链**：见上述各子链路；其中 `scripts/check-spec.js` 的行首 `^` 正则对 2 空格缩进的 YAML 键 0/70、0/50 命中，导致 CI `check-spec` 长期绿灯空转，直接放过 `contracts/error-codes.yaml` 真实语法损坏。
- **认证/授权/租户隔离**：改密后被盗 refresh/access token 持续有效；禁用/删除用户后活跃 access token 持续有效至 TTL 结束且解禁后旧 refresh token 复活；IAM refresh token 被窃后可无限次与合法用户并发复用且无重放感知。
- **数据库约束**：`iam_refresh_tokens` 有 `revoked`/`revoked_at` 列但未在 refresh 轮换、改密、禁用/删用户时更新；可利用原子条件 `UPDATE iam_refresh_tokens SET revoked = TRUE, revoked_at = NOW() WHERE id = ? AND revoked = FALSE` 检测重放（`rows_affected == 0` 即重放并撤销该用户全部会话）。
- **JWT Claims 生成与消费链**：改密、禁用/删用户未写 `perm_epoch` 与 `iam.permission.changed`，Gateway 持续放行旧 JWT。
- **实际利用条件**：正常业务触发（改密、禁用账号、刷新令牌、提交 PR 改契约 YAML）即 100% 触发。
- **现有测试覆盖**：上述全部 5 个子项均无对应集成/负向测试。
- **最终结论**：**CONFIRMED**
- **风险级别**：High (P1)
- **建议修复方式**：
  1. `AuthService::refresh` 实现原子轮换（条件 `UPDATE ... WHERE id = ? AND revoked = FALSE`，`rows_affected == 0` 触发重放检测并撤销该用户全部 refresh sessions + 刷 `perm_epoch` + 返回 401；成功则签发全新 refresh token 写入新行）。
  2. `AuthService::change_password` 补上 `req.validate()`、撤销该用户全部 `iam_refresh_tokens`、写 `iam.permission.changed` outbox 并刷 `perm_epoch`（`reset_password` 同步补刷 `perm_epoch`）。
  3. `UserService::update`（状态变为非 active）与 `UserService::delete` 撤销该用户全部 `iam_refresh_tokens`、写 `iam.permission.changed` outbox 并刷 `perm_epoch`；`accept_invitation` 校验 `user.status.is_active()`。
  4. 修复 `scripts/check-spec.js`：改用 `js-yaml` 解析 `permissions.yaml` 和 `error-codes.yaml`（严格校验语法、重复键、命名格式、必填字段、且断言条目数 > 0 防止空过）；修复 OpenAPI Path Item 非 HTTP 方法字段误判与 `null` 崩溃；同步修复 `contracts/error-codes.yaml:174-185` 缺失的 6 个 key 并重跑 `contracts-gen.js` 恢复干净生成物。
