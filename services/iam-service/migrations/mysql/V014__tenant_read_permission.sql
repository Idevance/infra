-- V014: seed IAM_TENANT_READ (platform-only) and bind to platform_admin seed role
-- Platform admin 团队管理（租户列表）只读权限；IAM_TENANT_ 前缀为 platform-only，不授予 tenant_admin。

INSERT INTO iam_permissions (id, code, name, description, category, resource, action, sort_order, status, created_at, updated_at) VALUES
  ('perm-iam-tenant-read', 'IAM_TENANT_READ', '查看租户', '查看租户', 'api', 'tenant', 'read', 22, 'enabled', NOW(), NOW())
ON DUPLICATE KEY UPDATE
  name = VALUES(name),
  description = VALUES(description),
  category = VALUES(category),
  resource = VALUES(resource),
  action = VALUES(action),
  sort_order = VALUES(sort_order),
  status = VALUES(status),
  deleted_at = NULL,
  updated_at = NOW();

INSERT IGNORE INTO iam_role_permissions (role_id, permission_id, created_at)
SELECT 'role-platform-admin-seed', id, NOW() FROM iam_permissions WHERE code = 'IAM_TENANT_READ';