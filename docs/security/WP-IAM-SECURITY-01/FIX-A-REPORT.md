# WP-IAM-SECURITY-01 — FIX-A 实施报告（IAM 权限边界：P0-1 / P0-2）

- **分支**：`fix/wp-iam-security-fix-a-rbac-boundary`（base: `github/main` @ `282ac960`）
- **覆盖缺陷**：`IAM-P0-1`、`IAM-P0-2` 及跨租户角色/组织/全局权限表关联缺陷
- **设计规格**：`docs/superpowers/specs/2026-12-02-wp-iam-security-fix-a-design.md`

## 1. 修复内容汇总

1. **统一 RBAC 与安全策略模块**（`services/iam-service/src/authz.rs`）：
   - 定义 `PLATFORM_TENANT_ID = 1`、保留角色码 `RESERVED_ROLE_CODES = ["platform_admin", "tenant_admin"]`（大小写不敏感、忽略前后空白）。
   - 定义平台专属权限过滤 `is_platform_only_permission` 及双方言 SQL 谓词 `TENANT_DELEGABLE_PERM_SQL_PREDICATE`（严格排除 `IAM_TENANT_*`、`TOKEN_*`、`SYS_*`、`CFG_CONFIG_REVEAL`、`AUD_LOG_EXPORT`）。
   - 收敛 `can_grant_cross_tenant`：仅 `user.tenant_id == 1 && roles.contains("platform_admin")` 才签出 `ct=true`。
2. **封闭匿名租户注册与全权限授予**（`IAM-P0-1`）：
   - `services/api-gateway/config/routes/iam.router.toml`：移除 `/v1/iam/tenants` 的 `public = true`。
   - `services/iam-service/src/routes/tenants.rs`：强制提取 `Principal` 并校验 `require_platform_permission(&principal, perms::IAM_TENANT_CREATE)`。
   - `services/iam-service/src/service/tenant_svc.rs`（MySQL & PostgreSQL 双臂）与 `user_svc.rs`（首用户路径）：新租户 `tenant_admin` 仅获得租户可委派权限，排除全部平台专属权限。
3. **IAM 全部管理路由补齐显式 RBAC 授权**（`IAM-P0-2`）：
   - `routes/users.rs`、`routes/roles.rs`、`routes/permissions.rs`、`routes/org_units.rs` 全部 33 个管理端点均强制提取 `Principal` 并执行 fail-closed 权限码检查（`IAM_USER_*`、`IAM_ROLE_*`、`IAM_PERM_READ`、`IAM_PERM_ASSIGN`、`IAM_ORG_*`）。
   - `GET /iam/permissions*` 补齐缺失的 `Principal` 提取与 `IAM_PERM_READ` 校验；`POST/PUT/DELETE /iam/permissions*` 限制为平台管理员 + `IAM_PERM_ASSIGN`。
4. **保留角色保护与跨租户封堵**：
   - `RoleService::create` 拦截保留角色码；`update`/`delete` 禁止禁用或删除保留角色、禁止非平台管理员变更 `platform_admin`。
   - `RoleService::assign_permissions` 禁止非平台管理员授予平台专属权限；`assign_user_roles` 与 `UserService::create` 严格校验 `role_ids` 同租户 active 且禁止非平台管理员绑定 `platform_admin`。
   - `AuthService::get_user_roles` 增加 `AND r.tenant_id = ?`。
   - `OrgService::update` 校验 `parent_id` 同租户；`OrgService::assign_users` 校验 `user_ids` 全属当前租户（并修复 PG 臂多余参数绑定）。
5. **OpenAPI 同步**：已运行 `node scripts/dump-openapi-specs.js` 同步 `services/iam-service/openapi.yaml`。

## 2. 本地验证结果（MySQL + PostgreSQL 双库 + 门禁）

| 检查项 | 结果 |
| --- | --- |
| `iam_service` lib 单测（含 `authz` 边界单测） | PASS (36/36) |
| `rbac_security_boundary_test`（MySQL + PostgreSQL 双库全量负向测试） | PASS (2/2) |
| `tenant_isolation_test` / `tenant_register_test` / `tenant_hardening_test` | PASS (4/4, 5/5, 2/2) |
| `permission_changed_test` / `permission_create_test` / `user_roles_assign_test` | PASS (10/10, 1/1, 7/7) |
| `pg_roundtrip_test`（PostgreSQL 迁移与 CRUD 往返） | PASS (6/6) |
| `api_gateway` `routes_loader_test`（含 `/v1/iam/tenants` 非公开断言） | PASS (7/7) |
| `check-service-standard` / `check-spec` / `check-db-naming` / `check-pg-migrations` / `check-tenant-scope` / `test-logic --check` | PASS |
| `cargo fmt --check` & `cargo clippy -p iam_service -p api_gateway --all-targets -- -D warnings` | PASS (0 warnings) |
