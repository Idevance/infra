# WP-IAM-SECURITY-01 FIX-A 设计规格：IAM 权限边界加固（P0-1 / P0-2）

- **日期**：2026-12-02
- **关联缺陷**：`IAM-P0-1`、`IAM-P0-2` 及审计关联发现（跨租户角色/组织绑定、全局权限表暴露、保留角色保护缺失）

## 1. 目标

1. 禁止匿名创建租户及自动向新租户管理员授予平台级全量权限。
2. 禁止普通用户或租户管理员通过角色创建、角色修改或用户角色绑定获取 `platform_admin`（`ct=true`）或平台专属权限。
3. 保护保留角色（`platform_admin`、`tenant_admin`）不被创建、禁用、改码或删除。
4. 为 IAM 全部 33 个管理路由补齐显式 RBAC 权限码校验（默认 fail-closed 返回 403）。
5. 封堵 `UserService::create`（`role_ids`）、`AuthService::get_user_roles`、`OrgService::assign_users` 与 `OrgService::update`（`parent_id`）的跨租户引用漏洞。

## 2. 策略设计

- **平台租户常量**：`PLATFORM_TENANT_ID = 1`。
- **保留角色码**：`platform_admin`、`tenant_admin`（大小写不敏感、忽略前后空白校验）。
- **平台专属权限清单**（严禁自动授予普通租户 `tenant_admin`，且严禁非平台管理员分配给角色）：
  - 前缀：`IAM_TENANT_`、`TOKEN_`、`SYS_`
  - 显式权限：`CFG_CONFIG_REVEAL`、`AUD_LOG_EXPORT`
- **`ct=true` 判定收敛**：仅当 `user.tenant_id == 1 && roles.contains("platform_admin")`（且角色查询强制 `r.tenant_id = user.tenant_id`）才签发 `ct=true`。
- **路由 RBAC 映射**：
  - `POST /iam/tenants`：平台管理员（`cross_tenant && tenant_id == 1 && has_role("platform_admin")`）+ `IAM_TENANT_CREATE`（同时从 `api-gateway/config/routes/iam.router.toml` 删除 `public = true`）。
  - `GET /iam/users*` → `IAM_USER_READ`；`POST /iam/users` → `IAM_USER_CREATE`；`PUT /iam/users/{id}` → `IAM_USER_UPDATE`；`DELETE /iam/users/{id}` → `IAM_USER_DELETE`。
  - `GET /iam/roles*` → `IAM_ROLE_READ`；`POST /iam/roles` → `IAM_ROLE_CREATE`；`PUT /iam/roles/{id}` → `IAM_ROLE_UPDATE`；`DELETE /iam/roles/{id}` → `IAM_ROLE_DELETE`；`PUT /iam/roles/{id}/permissions` → `IAM_PERM_ASSIGN`；`PUT /iam/users/{id}/roles` → `IAM_ROLE_UPDATE`。
  - `GET /iam/permissions*` → `Principal` + `IAM_PERM_READ`；`POST/PUT/DELETE /iam/permissions*` → 平台管理员 + `IAM_PERM_ASSIGN`。
  - `GET /iam/org-units*` → `IAM_ORG_READ`；`POST /iam/org-units` → `IAM_ORG_CREATE`；`PUT /iam/org-units/{id}` & `PUT /iam/org-units/{id}/users` → `IAM_ORG_UPDATE`；`DELETE /iam/org-units/{id}` → `IAM_ORG_DELETE`。

## 3. 验证计划

- 负向测试覆盖：未认证创建租户（401）、非平台管理员创建租户（403）、普通用户创建 `platform_admin`（403）、租户管理员给自己角色授平台权限（403）、低权限用户调用所有管理接口（403）、跨租户修改角色/分配角色/绑定部门用户（403/404/400）、禁用或删除保留角色（403）、新租户注册排除平台权限（MySQL + PostgreSQL 双库验证）。
