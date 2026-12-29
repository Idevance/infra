-- PG 版：与 mysql V014 语义对齐（TIMESTAMPTZ/BIGINT 有符号/ON CONFLICT）
-- iam-service PostgreSQL V014 — 与 mysql/V014__tenant_read_permission.sql 版本号与语义对齐。
-- V014: seed IAM_TENANT_READ (platform-only) and bind to platform_admin seed role.
-- IAM_TENANT_ 前缀为 platform-only，不授予 tenant_admin。
-- 注意：注释里不得出现 ASCII 分号（执行器按分号切分）。

INSERT INTO iam_permissions (id, code, name, description, category, resource, action, sort_order, status, created_at, updated_at) VALUES
  ('perm-iam-tenant-read', 'IAM_TENANT_READ', '查看租户', '查看租户', 'api', 'tenant', 'read', 22, 'enabled', CURRENT_TIMESTAMP(3), CURRENT_TIMESTAMP(3))
ON CONFLICT (code) DO UPDATE SET
  name = EXCLUDED.name,
  description = EXCLUDED.description,
  category = EXCLUDED.category,
  resource = EXCLUDED.resource,
  action = EXCLUDED.action,
  sort_order = EXCLUDED.sort_order,
  status = EXCLUDED.status,
  deleted_at = NULL,
  updated_at = CURRENT_TIMESTAMP(3);

INSERT INTO iam_role_permissions (role_id, permission_id, created_at)
SELECT 'role-platform-admin-seed', id, CURRENT_TIMESTAMP(3) FROM iam_permissions WHERE code = 'IAM_TENANT_READ'
ON CONFLICT (role_id, permission_id) DO NOTHING;