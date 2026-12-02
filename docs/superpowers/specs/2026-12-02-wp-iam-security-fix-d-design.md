# WP-IAM-SECURITY-01 FIX-D 设计规格：70 契约权限码双库播种与失效授权过滤（P0-6 / P0-7）

- **日期**：2026-12-02
- **关联缺陷**：`IAM-P0-6`、`IAM-P0-7` 及关联的禁用/删除用户会话失效

## 1. 目标

1. MySQL 与 PostgreSQL 双库幂等播种 `contracts/permissions.yaml` 定义的全部 **70 个契约权限码**（V013 迁移）。
   - `role-platform-admin-seed` 绑定全部 70 个契约权限码。
   - `role-tenant-admin-seed` 仅绑定 57 个租户可委派权限码（严格排除 `IAM_TENANT_*`、`TOKEN_*`、`SYS_*`、`CFG_CONFIG_REVEAL`、`AUD_LOG_EXPORT`）。
2. 修复全部 JWT Claims 与内部同步查询的失效授权过滤（P0-7）：
   - `AuthService::get_user_permissions` 联表 `iam_roles`，强制 `r.tenant_id = ? AND r.status = 'active' AND r.deleted_at IS NULL AND p.status = 'enabled' AND p.deleted_at IS NULL`。
   - `AuthService::get_user_roles` 强制 `r.tenant_id = ? AND r.status = 'active' AND r.deleted_at IS NULL`。
   - `UserService::get_claims`：`roles` 补上 `r.status = 'active'`；`permissions` 补上 `DISTINCT`、`r.status = 'active'`、`r.deleted_at IS NULL`、`p.status = 'enabled'`。
   - `internal_membership` 过滤禁用与软删除角色。
3. 禁用/删除用户即时失效（P0-7 / P1-4 关联）：
   - `UserService::update`（状态变为非 `active`）与 `UserService::delete` 在同事务撤销该用户全部 `iam_refresh_tokens` 并写 `iam.permission.changed` outbox，提交后立即 `stamp_perm_epochs`。
   - `SelfService::accept_invitation` 校验用户必须为 `active`。

## 2. 验证计划

- 双库集成测试（MySQL + PostgreSQL）：
  - 迁移后校验数据库中完整存在 `contracts/permissions.yaml` 全部 70 个权限码（对比 `digua_authz::perms::is_valid`）。
  - 验证 `platform_admin` 拥有 70 码、`tenant_admin` 拥有 57 个租户级权限且不含平台专属权限。
  - #11 禁用角色 & 软删除角色后，登录/`refresh`/`get_claims` 均不再返回该角色及其权限。
  - #12 禁用权限后，登录/`refresh`/`get_claims` 均不再返回该权限。
  - 禁用用户 / 软删除用户后，全部 `iam_refresh_tokens` 立即被标记 `revoked = TRUE`、写入 `iam.permission.changed` outbox、且 Redis `perm_epoch` 立即生效；`get_claims` 返回 `UserNotFound`。
