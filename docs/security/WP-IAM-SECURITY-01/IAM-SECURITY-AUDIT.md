# WP-IAM-SECURITY-01 — LMMS IAM / RBAC / JWT / Token / API Gateway 独立安全审计报告

- **审计基线**：`github/main` @ `282ac96085a24df871bc7a0268e630644c2a6a1b`
- **审计日期**：2026-12-02
- **审计范围**：`services/api-gateway`、`services/iam-service`、`services/token-service`、`services/prue_backend`、`services/notification-service`、`services/audit-service`、`services/file-service`、`libs/common-jwt`、`libs/jwt-ctx`、`libs/authz`、`libs/common-cache`、`libs/common-event`、`contracts/`、`scripts/check-spec.js` 及 MySQL/PostgreSQL 迁移集。
- **审计方法**：纯静态全链路源码追踪（Gateway → 下游服务 Router/Handler → Service → SQL/DB 约束/Redis/RabbitMQ）+ 契约/生成物/数据库种子三方集合比对 + 现有测试覆盖核验。

---

## 1. 执行摘要

本次独立审计对初步报告的 **12 项发现（8 项 P0 + 4 项 P1）** 进行了逐行源码与调用链复核：**12 项全部确认成立（12/12 CONFIRMED）**，并在追踪调用链时识别出若干叠加放大漏洞（跨租户角色/部门绑定、全局权限表匿名读/越权写、`contracts/error-codes.yaml` 真实损坏被 `check-spec.js` 漏检并污染代码生成产物、`JWKSCache::get` 的 `try_read()` 并发误拒等）。

| 编号 | 主题 | 独立结论 | 风险等级 | 核心根因 |
| --- | --- | --- | --- | --- |
| **IAM-P0-1** | 未认证租户注册、全权限授予与 `platform_admin` 提权链 | **CONFIRMED** | Critical (P0) | `POST /v1/iam/tenants` 匿名公开；注册时将 `iam_permissions` 全表 enabled 权限授予新 `tenant_admin`；无保留角色保护且 `UserService::create` 不校验 `role_ids` 租户归属，存在两条零前置条件匿名提权至 `platform_admin` (`ct=true`) 的完整链 |
| **IAM-P0-2** | IAM 管理路由缺少 RBAC 授权 | **CONFIRMED** | Critical (P0) | `services/iam-service/src/` 下 `has_permission`/`has_role`/`digua_authz::perms` 调用次数为 **0**；33 个管理端点无任何权限码校验，`GET /iam/permissions*` 甚至未声明 `Principal` 提取器 |
| **IAM-P0-3** | Session 撤销 IDOR | **CONFIRMED** | Critical (P0) | `DELETE /iam/auth/sessions/{session_id}` 显式 `let _ = principal;` 丢弃调用者身份，SQL 仅 `WHERE id = ?`，支持跨用户、跨租户撤销会话 |
| **IAM-P0-4** | `PermEpochCache` Key-0 碰撞 | **CONFIRMED** | Critical (P0) | `api-gateway/src/middleware/mod.rs:296` 执行 `claims.sub.parse::<u64>().unwrap_or(0u64)`，所有 `nanoid`/字符串 `sub` 100% 折叠到 Key `0`，造成权限撤销绕过与全站连坐 401 DoS |
| **IAM-P0-5** | Token 类型混淆 & Refresh 重放保护缺陷 | **CONFIRMED** | Critical (P0) | Gateway、`verify_token`、`Principal`、`POST /tokens/refresh` 均不校验 `scope`/`purpose`/`typ`；Refresh/Access/Service 令牌双向混淆；`/tokens/refresh` 重放检查非原子且 DB 故障 `unwrap_or(false)` fail-open、写失败吞错 |
| **IAM-P0-6** | 70 个契约权限码未播种数据库 | **CONFIRMED** | Critical (P0) | `contracts/permissions.yaml` 定义 70 个权限码，Rust/TS 生成代码 70/70 一致，但 MySQL 与 PostgreSQL 迁移均 **0/70** 播种，仅播 1 个契约外 `IAM_SYSTEM_READ`，代码中无动态播种 |
| **IAM-P0-7** | 禁用角色、删除角色及禁用权限进入 JWT | **CONFIRMED** | Critical (P0) | `AuthService::get_user_permissions` 未 JOIN `iam_roles`（禁用/软删角色权限仍进 JWT）；`UserService::get_claims` 缺 `r.status='active'`、`r.deleted_at IS NULL`（权限查询）、`p.status='enabled'` |
| **IAM-P0-8** | 公开 Token 撤销接口及撤销机制失效 | **CONFIRMED** | Critical (P0) | `POST /v1/tokens/revoke` 网关 `public=true` 且下游无认证；写入 DB `token_revoked_jtis` 但生产验签链 0 次读取；Gateway 仅查 Redis 黑名单且 Redis 异常 fail-open |
| **IAM-P1-1** | Audience 与标准 Claims 隔离不足 | **CONFIRMED** | High (P1) | Gateway `verify_token(..., None)` 与 `Principal` 均不验 `aud`/`iss`/`nbf`/`jti`；IAM/Notification/Prue/Token web 管理路由未验 `aud`；`service-jwt` 签发信任调用方自由传入 `tid`/`ct`；OAuth `access_token` 缺 `aud` |
| **IAM-P1-2** | Token Service 高危管理接口缺少调用方 allowlist | **CONFIRMED** | High (P1) | `/admin/keys*`、`/admin/oauth-clients*`、`/api-keys`、`/tokens/user-jwt`、`/tokens/resource`、`/internal/bootstrap/*` 仅校验 `aud="token-service"`，无调用方 `sub` allowlist |
| **IAM-P1-3** | JWKS 密钥轮换后未知 `kid` 无即时刷新 | **CONFIRMED** | High (P1) | `verify_token` 遇未知 `kid` 直接报错 `Malformed("unknown kid")`，各服务均 3600s 定时轮询导致轮换后最长 1h 401；`JWKSCache::get` 使用 `try_read()` 在写锁刷新时并发误拒 |
| **IAM-P1-4** | Refresh 轮换/重放、改密/禁用失效及 `check-spec.js` 空过 | **CONFIRMED** | High (P1) | IAM `/iam/auth/refresh` 原样返旧 refresh token；改密/禁用/删用户均不撤销会话也不刷 `perm_epoch`；`perm_consumer` 用 `ephemeral` 无 DLX 队列且不刷本地缓存；`check-spec.js` L31/L75 `^` 正则 0% 命中，真实漏检损坏的 `error-codes.yaml` |

---

## 2. 专题审查结论（对应任务 §3.1 – §3.5）

### 2.1 IAM 权限体系（§3.1）

1. **匿名入口风险**：`POST /v1/iam/tenants` 在 `services/api-gateway/config/routes/iam.router.toml:1-5` 设为 `public = true`，下游 `services/iam-service/src/routes/tenants.rs:33` 无 `Principal` 提取器，无邀请码/注册开关/管理员鉴权。
2. **仅验认证不验权限**：全部 33 个用户/角色/权限/组织管理路由无一调用 `Principal::has_permission`；`GET /iam/permissions`（`routes/permissions.rs:39`）与 `GET /iam/permissions/{id}`（`routes/permissions.rs:96`）甚至未提取 `Principal`，内网直连可匿名遍历。
3. **保留角色与 `platform_admin` 提权**：
   - `iam_roles` 唯一约束为 `UNIQUE(tenant_id, code)`，但 `RoleService::create` 不拦截保留码 `platform_admin` / `tenant_admin`。
   - `AuthService::issue_session` (`auth_svc.rs:206`)、`AuthService::refresh` (`auth_svc.rs:293`)、`UserService::get_claims` (`user_svc.rs:815`) 仅凭 `roles.iter().any(|r| r == "platform_admin")` 即签出 `"ct": true`，未限制必须来自默认平台租户（`tenant_id == 1`）的受信任系统角色。
   - `RoleService::update`/`delete`/`assign_permissions` 无内置保留角色保护。
4. **全局权限表暴露**：`iam_permissions` 无 `tenant_id`，任意租户任意登录用户均可 `POST/PUT/DELETE /v1/iam/permissions*`（含伪造 `TOKEN_BOOTSTRAP_CREATE` 等高危权限码或删除核心权限导致全平台 DoS）。
5. **非 fail-closed 兜底**：`services/notification-service/src/auth.rs:10,24` 因 P0-6 种子缺失被迫写 `|| self.is_admin()` 绕过权限码判断。

### 2.2 JWT 与 Token 体系（§3.2）

1. **三类令牌混用**：`user_jwt`/`access_token`（`scope="access"`）、`refresh_token`（`scope="refresh"`）、`service_jwt`（`purpose="service"`）共享同一 RS256 密钥与 JWKS，但消费侧（`common-jwt/src/verify.rs`、`api-gateway/src/middleware/mod.rs`、`jwt-ctx/src/principal.rs`）和刷新侧（`token-service/src/routes/refresh.rs`）均未校验 `scope`/`purpose`/`typ`。
2. **标准 Claims 校验缺口**：
   - `iss`：除 `token-service/src/routes/refresh.rs` 外，消费侧均不校验 `iss`；且签发侧不一致（`user_jwt`/`access`/`refresh` 用 `cfg.issuer`，`service_jwt` 硬编码 `"token-service"`）。
   - `nbf`：`jsonwebtoken 9.3.1` 默认 `validate_nbf = false`，`verify_token` 未开启。
   - `aud`：Gateway 传 `None`，`Principal::from_request_parts` 传 `None`；IAM/Notification/Prue 的全部业务路由未校验 `aud`。
   - `jti`：`service_jwt` 未签 `jti`；Gateway 仅读 `jti` 查 Redis 黑名单，缺失时回落 `""` 不拒绝。
3. **撤销双轨脱节**：`POST /v1/tokens/revoke` 公开可调用但只写 `token_revoked_jtis`（无消费方）；Gateway 只读 Redis `{prefix}blacklist:{jti}` 且 Redis 失败 fail-open。
4. **Refresh 轮换与重放**：
   - `iam-service` `POST /iam/auth/refresh` 不轮换旧 Refresh Token（`auth_svc.rs:322`）。
   - `token-service` `POST /tokens/refresh` 先 `SELECT` 再 `INSERT`（TOCTOU），读失败 `unwrap_or(false)` fail-open，写失败 `let _ =` 吞错，且不检查 `client.status`/`expires_at`/`grant_types`。
5. **密钥轮换中断**：`JWKSCache` 3600s 轮询，无未知 `kid` 按需刷新（且 `get` 用 `try_read()` 存在写锁竞态）。

### 2.3 多租户安全（§3.3）

已实证的跨租户击穿点共 6 处：
1. **匿名创建租户 + 提权 `ct=true`**：任意外部攻击者经 `/v1/iam/tenants` → 自建 `platform_admin` 角色 → 获取 `TenantScope::CrossTenant` 读写全平台租户数据。
2. **`UserService::create` 跨租户绑定 `role_ids`**（`user_svc.rs:102,176-181`）：未校验 `role_ids` 属于当前租户，可直接绑定默认租户的 `role-platform-admin-seed`，且 `AuthService::get_user_roles` (`auth_svc.rs:423`) 无 `r.tenant_id = ?` 过滤。
3. **`DELETE /iam/auth/sessions/{session_id}` 跨租户撤销会话**（`routes/auth.rs:194-206`、`auth_svc.rs:362-370`）。
4. **`OrgService::assign_users` 跨租户绑定用户**（`org_svc.rs:426-512`）与 **`OrgService::update` 跨租户修改 `parent_id`**（`org_svc.rs:232-270`）。
5. **全局 `iam_permissions` 表跨租户篡改/级联删除**（`routes/permissions.rs`、`permission_svc.rs`）。
6. **`POST /tokens/service-jwt` 自由声明 `tid` 与 `ct=true`**（`token-service/src/routes/service_jwt.rs:22-32,100-112`），持有任意 grant 的服务可自由铸造 `ct=true` 的 service JWT 访问 `prue_backend` 等未限 `aud` 的服务。

### 2.4 权限缓存与失效一致性（§3.4）

1. **Key-0 碰撞**：`PermEpochCache` 以 `u64` 为键，`claims.sub.parse::<u64>().unwrap_or(0u64)` 使所有字符串/nanoid `user_id` 全部碰撞到 `0`。
2. **多重 Fail-open**：
   - Gateway 查 Redis `get_perm_epoch` 失败 `.ok().flatten()` 变 `None` 并**负缓存 5 秒**。
   - Gateway 查 Redis 黑名单失败返回 `false`。
   - `perm_consumer` 使用 `subscribe_ephemeral`（`durable: false, auto_delete: true, with_dlx: false`），网关重启/断连/短暂抖动均导致 `iam.permission.changed` 事件永久丢失且无 DLQ。
   - `perm_consumer` 写完 Redis 不失效本实例 `PermEpochCache`（最多 5 秒滞后）。
   - `iat` 与 `perm_epoch` 同为秒级且判断 `iat < e`，同秒先签发后变更（`iat == e`）漏放。

### 2.5 契约、代码生成、数据库种子与自动化校验（§3.5）

1. **三方一致性结论**：
   - `contracts/permissions.yaml`（70 码）↔ `libs/authz/src/perms.rs`（70 码）↔ `packages/contracts/src/permissions.ts`（70 码）：**一致**。
   - 上述 70 码 ↔ `services/iam-service/migrations/{mysql,postgres}/`：**0/70 交集**；数据库仅播种契约外 1 码 `IAM_SYSTEM_READ`。
2. **`scripts/check-spec.js` 失效**：
   - L31 `const pattern = /^([A-Z_]+):/;` 与 L75 `const pattern = /^([A-Z_]+[0-9]+):/;` 行首锚点导致缩进 YAML 匹配数为 **0/70** 与 **0/50**。
   - 已造成真实事故：`contracts/error-codes.yaml` L174-185 缺失 6 个 error key（`js-yaml` 解析直接抛 `duplicated mapping key`），手写解析器 `gen-rust.js`/`gen-ts.js` 未报错并静默覆盖了 `FILE_DELETE_4002`（`codes.rs:106`、`error-codes.ts:107` 已被污染为 `"refine forbidden for caller"` / `Forbidden`）。
   - `validateOpenApiSpec` 对 Path Item 合法数组字段 `parameters`/`servers` 误报缺 `operationId`，遇 `null` 崩溃，且未做契约与数据库种子交叉检查。

---

## 3. 关联交付物索引

- 逐项详细矩阵（12 项完整取证字段）：[`IAM-SECURITY-AUDIT-MATRIX.md`](./IAM-SECURITY-AUDIT-MATRIX.md)
- 威胁模型与攻击链推演：[`IAM-SECURITY-THREAT-MODEL.md`](./IAM-SECURITY-THREAT-MODEL.md)
- 分阶段修复蓝图（FIX-A ~ FIX-E）：[`IAM-SECURITY-FIX-PLAN.md`](./IAM-SECURITY-FIX-PLAN.md)
