# WP-IAM-SECURITY-01 — FIX-D 实施报告（权限正确性：P0-6 / P0-7）

- **分支**：`fix/wp-iam-security-fix-d-perms-integrity`（base: `github/main` @ `282ac960`）
- **覆盖缺陷**：`IAM-P0-6`、`IAM-P0-7` 及关联的禁用/删除用户会话与权限失效
- **设计规格**：`docs/superpowers/specs/2026-12-02-wp-iam-security-fix-d-design.md`

## 1. 修复内容汇总

1. **70 个契约权限码 MySQL & PostgreSQL 双库幂等播种（`IAM-P0-6`）**：
   - 新增 `services/iam-service/migrations/mysql/V013__seed_contract_permissions.sql` 与 `services/iam-service/migrations/postgres/V013__seed_contract_permissions.sql`，并在 `services/iam-service/src/db.rs` 通过 `V013_MARKER_TABLE` 接入 `ensure_schema`。
   - 完整幂等播种 `contracts/permissions.yaml` 定义的全部 70 个权限码（与 `digua_authz::perms`、`packages/contracts/src/permissions.ts` 100% 对齐）。
   - `role-platform-admin-seed` 绑定全部 70 码；`role-tenant-admin-seed` 仅绑定 57 个租户可委派码（排除 `IAM_TENANT_*`、`TOKEN_*`、`SYS_*`、`CFG_CONFIG_REVEAL`、`AUD_LOG_EXPORT`）。
2. **禁用角色、软删除角色与禁用权限全链路过滤（`IAM-P0-7`）**：
   - `services/iam-service/src/service/auth_svc.rs`：
     - `get_user_roles` 增加 `AND r.tenant_id = ?`。
     - `get_user_permissions` 联表 `iam_roles r`，强制 `r.tenant_id = ? AND r.status = 'active' AND r.deleted_at IS NULL AND p.status = 'enabled' AND p.deleted_at IS NULL`。
   - `services/iam-service/src/service/user_svc.rs`（`get_claims`）：
     - `roles` 补齐 `AND r.status = 'active'`。
     - `permissions` 补齐 `DISTINCT` + `AND r.status = 'active' AND r.deleted_at IS NULL AND p.status = 'enabled'`。
   - `services/iam-service/src/routes/internal_membership.rs`（MySQL & PostgreSQL 双臂）：联表过滤禁用/软删除角色与非活跃用户。
3. **禁用 / 删除用户会话与权限即时失效**：
   - `UserService::update`（状态变更为非 `active`）与 `UserService::delete` 在同事务内撤销全部 `iam_refresh_tokens`、写入 `iam.permission.changed` outbox，提交后立即 `stamp_perm_epochs`；重新启用账号不会复活已被撤销的旧 refresh token。
   - `SelfService::accept_invitation` 补齐 `user.status.is_active()` 检查。

## 2. 本地验证结果

| 检查项 | 结果 |
| --- | --- |
| `permissions_integrity_fix_d_test`（MySQL + PostgreSQL 双库：70 码对齐 + #11/#12 + 禁用/删除用户失效） | PASS (2/2) |
| `iam_service` lib 单测 / `internal_membership_test` / `pg_roundtrip_test` / `tenant_hardening_test` / `tenant_register_test` | PASS (32/32, 7/7, 6/6, 2/2, 5/5) |
| `check-service-standard` / `check-spec` / `check-db-naming` / `check-pg-migrations` / `check-tenant-scope` / `test-logic --check` | PASS |
| `cargo fmt --check` & `cargo clippy -p iam_service --all-targets -- -D warnings` | PASS (0 warnings) |
