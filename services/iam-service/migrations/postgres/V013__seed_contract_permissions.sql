-- WP-IAM-SECURITY-01 FIX-D (IAM-P0-6): seed ALL 70 contract permission codes (PostgreSQL)
-- Idempotent upsert keeps deployed rows aligned with contracts/permissions.yaml
-- platform_admin receives all 70 codes, tenant_admin receives only tenant-delegable codes

INSERT INTO iam_permissions (id, code, name, description, category, resource, action, sort_order, status, created_at, updated_at) VALUES
  ('perm-iam-user-create', 'IAM_USER_CREATE', '创建用户', '创建用户', 'api', 'user', 'create', 1, 'enabled', NOW(), NOW()),
  ('perm-iam-user-read', 'IAM_USER_READ', '查看用户', '查看用户', 'api', 'user', 'read', 2, 'enabled', NOW(), NOW()),
  ('perm-iam-user-update', 'IAM_USER_UPDATE', '编辑用户', '编辑用户', 'api', 'user', 'update', 3, 'enabled', NOW(), NOW()),
  ('perm-iam-user-delete', 'IAM_USER_DELETE', '删除用户', '删除用户', 'api', 'user', 'delete', 4, 'enabled', NOW(), NOW()),
  ('perm-iam-user-export', 'IAM_USER_EXPORT', '导出用户', '导出用户', 'api', 'user', 'export', 5, 'enabled', NOW(), NOW()),
  ('perm-iam-user-import', 'IAM_USER_IMPORT', '导入用户', '导入用户', 'api', 'user', 'import', 6, 'enabled', NOW(), NOW()),
  ('perm-iam-role-create', 'IAM_ROLE_CREATE', '创建角色', '创建角色', 'api', 'role', 'create', 7, 'enabled', NOW(), NOW()),
  ('perm-iam-role-read', 'IAM_ROLE_READ', '查看角色', '查看角色', 'api', 'role', 'read', 8, 'enabled', NOW(), NOW()),
  ('perm-iam-role-update', 'IAM_ROLE_UPDATE', '编辑角色', '编辑角色', 'api', 'role', 'update', 9, 'enabled', NOW(), NOW()),
  ('perm-iam-role-delete', 'IAM_ROLE_DELETE', '删除角色', '删除角色', 'api', 'role', 'delete', 10, 'enabled', NOW(), NOW()),
  ('perm-iam-perm-read', 'IAM_PERM_READ', '查看权限', '查看权限', 'api', 'perm', 'read', 11, 'enabled', NOW(), NOW()),
  ('perm-iam-perm-assign', 'IAM_PERM_ASSIGN', '分配权限', '分配权限', 'api', 'perm', 'assign', 12, 'enabled', NOW(), NOW()),
  ('perm-iam-menu-create', 'IAM_MENU_CREATE', '创建菜单', '创建菜单', 'api', 'menu', 'create', 13, 'enabled', NOW(), NOW()),
  ('perm-iam-menu-read', 'IAM_MENU_READ', '查看菜单', '查看菜单', 'api', 'menu', 'read', 14, 'enabled', NOW(), NOW()),
  ('perm-iam-menu-update', 'IAM_MENU_UPDATE', '编辑菜单', '编辑菜单', 'api', 'menu', 'update', 15, 'enabled', NOW(), NOW()),
  ('perm-iam-menu-delete', 'IAM_MENU_DELETE', '删除菜单', '删除菜单', 'api', 'menu', 'delete', 16, 'enabled', NOW(), NOW()),
  ('perm-iam-org-create', 'IAM_ORG_CREATE', '创建部门', '创建部门', 'api', 'org', 'create', 17, 'enabled', NOW(), NOW()),
  ('perm-iam-org-read', 'IAM_ORG_READ', '查看部门', '查看部门', 'api', 'org', 'read', 18, 'enabled', NOW(), NOW()),
  ('perm-iam-org-update', 'IAM_ORG_UPDATE', '编辑部门', '编辑部门', 'api', 'org', 'update', 19, 'enabled', NOW(), NOW()),
  ('perm-iam-org-delete', 'IAM_ORG_DELETE', '删除部门', '删除部门', 'api', 'org', 'delete', 20, 'enabled', NOW(), NOW()),
  ('perm-iam-tenant-create', 'IAM_TENANT_CREATE', '注册租户', '注册租户', 'api', 'tenant', 'create', 21, 'enabled', NOW(), NOW()),
  ('perm-cfg-config-create', 'CFG_CONFIG_CREATE', '创建配置项', '创建配置项', 'api', 'config', 'create', 22, 'enabled', NOW(), NOW()),
  ('perm-cfg-config-read', 'CFG_CONFIG_READ', '查看配置项', '查看配置项', 'api', 'config', 'read', 23, 'enabled', NOW(), NOW()),
  ('perm-cfg-config-update', 'CFG_CONFIG_UPDATE', '编辑配置项', '编辑配置项', 'api', 'config', 'update', 24, 'enabled', NOW(), NOW()),
  ('perm-cfg-config-delete', 'CFG_CONFIG_DELETE', '删除配置项', '删除配置项', 'api', 'config', 'delete', 25, 'enabled', NOW(), NOW()),
  ('perm-cfg-config-reveal', 'CFG_CONFIG_REVEAL', '查看敏感配置项明文', '查看敏感配置项明文', 'api', 'config', 'reveal', 26, 'enabled', NOW(), NOW()),
  ('perm-cfg-namespace-create', 'CFG_NAMESPACE_CREATE', '创建配置命名空间', '创建配置命名空间', 'api', 'namespace', 'create', 27, 'enabled', NOW(), NOW()),
  ('perm-cfg-namespace-read', 'CFG_NAMESPACE_READ', '查看配置命名空间', '查看配置命名空间', 'api', 'namespace', 'read', 28, 'enabled', NOW(), NOW()),
  ('perm-cfg-namespace-update', 'CFG_NAMESPACE_UPDATE', '编辑配置命名空间', '编辑配置命名空间', 'api', 'namespace', 'update', 29, 'enabled', NOW(), NOW()),
  ('perm-cfg-namespace-delete', 'CFG_NAMESPACE_DELETE', '删除配置命名空间', '删除配置命名空间', 'api', 'namespace', 'delete', 30, 'enabled', NOW(), NOW()),
  ('perm-cfg-namespace-export', 'CFG_NAMESPACE_EXPORT', '导出命名空间配置', '导出命名空间配置', 'api', 'namespace', 'export', 31, 'enabled', NOW(), NOW()),
  ('perm-cfg-namespace-import', 'CFG_NAMESPACE_IMPORT', '导入命名空间配置', '导入命名空间配置', 'api', 'namespace', 'import', 32, 'enabled', NOW(), NOW()),
  ('perm-aud-log-read', 'AUD_LOG_READ', '查看审计日志', '查看审计日志', 'api', 'log', 'read', 33, 'enabled', NOW(), NOW()),
  ('perm-aud-log-export', 'AUD_LOG_EXPORT', '导出审计日志', '导出审计日志', 'api', 'log', 'export', 34, 'enabled', NOW(), NOW()),
  ('perm-ntf-template-create', 'NTF_TEMPLATE_CREATE', '创建通知模板', '创建通知模板', 'api', 'template', 'create', 35, 'enabled', NOW(), NOW()),
  ('perm-ntf-template-read', 'NTF_TEMPLATE_READ', '查看通知模板', '查看通知模板', 'api', 'template', 'read', 36, 'enabled', NOW(), NOW()),
  ('perm-ntf-template-update', 'NTF_TEMPLATE_UPDATE', '编辑通知模板', '编辑通知模板', 'api', 'template', 'update', 37, 'enabled', NOW(), NOW()),
  ('perm-ntf-template-delete', 'NTF_TEMPLATE_DELETE', '删除通知模板', '删除通知模板', 'api', 'template', 'delete', 38, 'enabled', NOW(), NOW()),
  ('perm-ntf-message-read', 'NTF_MESSAGE_READ', '查看站内信', '查看站内信', 'api', 'message', 'read', 39, 'enabled', NOW(), NOW()),
  ('perm-ntf-announcement-create', 'NTF_ANNOUNCEMENT_CREATE', '创建公告', '创建公告', 'api', 'announcement', 'create', 40, 'enabled', NOW(), NOW()),
  ('perm-ntf-announcement-publish', 'NTF_ANNOUNCEMENT_PUBLISH', '发布公告', '发布公告', 'api', 'announcement', 'publish', 41, 'enabled', NOW(), NOW()),
  ('perm-ntf-announcement-revoke', 'NTF_ANNOUNCEMENT_REVOKE', '撤销公告', '撤销公告', 'api', 'announcement', 'revoke', 42, 'enabled', NOW(), NOW()),
  ('perm-ntf-announcement-manage-read', 'NTF_ANNOUNCEMENT_MANAGE_READ', '查询本租户全部公告（管理视图）', '查询本租户全部公告（管理视图）', 'api', 'announcement', 'read', 43, 'enabled', NOW(), NOW()),
  ('perm-file-upload', 'FILE_UPLOAD', '上传文件', '上传文件', 'api', 'upload', 'upload', 44, 'enabled', NOW(), NOW()),
  ('perm-file-download', 'FILE_DOWNLOAD', '下载文件', '下载文件', 'api', 'download', 'download', 45, 'enabled', NOW(), NOW()),
  ('perm-file-delete', 'FILE_DELETE', '删除文件', '删除文件', 'api', 'delete', 'delete', 46, 'enabled', NOW(), NOW()),
  ('perm-file-read', 'FILE_READ', '查看文件列表与详情', '查看文件列表与详情', 'api', 'read', 'read', 47, 'enabled', NOW(), NOW()),
  ('perm-sys-setting-read', 'SYS_SETTING_READ', '查看系统设置', '查看系统设置', 'api', 'setting', 'read', 48, 'enabled', NOW(), NOW()),
  ('perm-sys-setting-update', 'SYS_SETTING_UPDATE', '编辑系统设置', '编辑系统设置', 'api', 'setting', 'update', 49, 'enabled', NOW(), NOW()),
  ('perm-token-bootstrap-read', 'TOKEN_BOOTSTRAP_READ', '查看 bootstrap token 元数据（不含明文）', '查看 bootstrap token 元数据（不含明文）', 'api', 'bootstrap', 'read', 50, 'enabled', NOW(), NOW()),
  ('perm-token-bootstrap-create', 'TOKEN_BOOTSTRAP_CREATE', '创建 bootstrap token', '创建 bootstrap token', 'api', 'bootstrap', 'create', 51, 'enabled', NOW(), NOW()),
  ('perm-token-bootstrap-update', 'TOKEN_BOOTSTRAP_UPDATE', '轮换 / 启停 bootstrap token', '轮换 / 启停 bootstrap token', 'api', 'bootstrap', 'update', 52, 'enabled', NOW(), NOW()),
  ('perm-token-bootstrap-delete', 'TOKEN_BOOTSTRAP_DELETE', '删除 bootstrap token', '删除 bootstrap token', 'api', 'bootstrap', 'delete', 53, 'enabled', NOW(), NOW()),
  ('perm-token-service-jwt-grant-read', 'TOKEN_SERVICE_JWT_GRANT_READ', '查看 Service JWT audience 授权关系', '查看 Service JWT audience 授权关系', 'api', 'service', 'read', 54, 'enabled', NOW(), NOW()),
  ('perm-token-service-jwt-grant-create', 'TOKEN_SERVICE_JWT_GRANT_CREATE', '创建 Service JWT audience 授权关系', '创建 Service JWT audience 授权关系', 'api', 'service', 'create', 55, 'enabled', NOW(), NOW()),
  ('perm-token-service-jwt-grant-update', 'TOKEN_SERVICE_JWT_GRANT_UPDATE', '启用 / 禁用 Service JWT audience 授权关系', '启用 / 禁用 Service JWT audience 授权关系', 'api', 'service', 'update', 56, 'enabled', NOW(), NOW()),
  ('perm-token-service-jwt-grant-delete', 'TOKEN_SERVICE_JWT_GRANT_DELETE', '删除 Service JWT audience 授权关系', '删除 Service JWT audience 授权关系', 'api', 'service', 'delete', 57, 'enabled', NOW(), NOW())
ON CONFLICT (code) DO UPDATE SET
  name = EXCLUDED.name,
  description = EXCLUDED.description,
  category = EXCLUDED.category,
  resource = EXCLUDED.resource,
  action = EXCLUDED.action,
  sort_order = EXCLUDED.sort_order,
  status = EXCLUDED.status,
  deleted_at = NULL,
  updated_at = NOW();

-- Bind all 57 platform contract permissions to platform_admin
INSERT INTO iam_role_permissions (role_id, permission_id, created_at)
SELECT 'role-platform-admin-seed', id, NOW() FROM iam_permissions WHERE code IN ('IAM_USER_CREATE','IAM_USER_READ','IAM_USER_UPDATE','IAM_USER_DELETE','IAM_USER_EXPORT','IAM_USER_IMPORT','IAM_ROLE_CREATE','IAM_ROLE_READ','IAM_ROLE_UPDATE','IAM_ROLE_DELETE','IAM_PERM_READ','IAM_PERM_ASSIGN','IAM_MENU_CREATE','IAM_MENU_READ','IAM_MENU_UPDATE','IAM_MENU_DELETE','IAM_ORG_CREATE','IAM_ORG_READ','IAM_ORG_UPDATE','IAM_ORG_DELETE','IAM_TENANT_CREATE','CFG_CONFIG_CREATE','CFG_CONFIG_READ','CFG_CONFIG_UPDATE','CFG_CONFIG_DELETE','CFG_CONFIG_REVEAL','CFG_NAMESPACE_CREATE','CFG_NAMESPACE_READ','CFG_NAMESPACE_UPDATE','CFG_NAMESPACE_DELETE','CFG_NAMESPACE_EXPORT','CFG_NAMESPACE_IMPORT','AUD_LOG_READ','AUD_LOG_EXPORT','NTF_TEMPLATE_CREATE','NTF_TEMPLATE_READ','NTF_TEMPLATE_UPDATE','NTF_TEMPLATE_DELETE','NTF_MESSAGE_READ','NTF_ANNOUNCEMENT_CREATE','NTF_ANNOUNCEMENT_PUBLISH','NTF_ANNOUNCEMENT_REVOKE','NTF_ANNOUNCEMENT_MANAGE_READ','FILE_UPLOAD','FILE_DOWNLOAD','FILE_DELETE','FILE_READ','SYS_SETTING_READ','SYS_SETTING_UPDATE','TOKEN_BOOTSTRAP_READ','TOKEN_BOOTSTRAP_CREATE','TOKEN_BOOTSTRAP_UPDATE','TOKEN_BOOTSTRAP_DELETE','TOKEN_SERVICE_JWT_GRANT_READ','TOKEN_SERVICE_JWT_GRANT_CREATE','TOKEN_SERVICE_JWT_GRANT_UPDATE','TOKEN_SERVICE_JWT_GRANT_DELETE')
ON CONFLICT (role_id, permission_id) DO NOTHING;

-- Bind only tenant-delegable platform permissions to tenant_admin
INSERT INTO iam_role_permissions (role_id, permission_id, created_at)
SELECT 'role-tenant-admin-seed', id, NOW() FROM iam_permissions WHERE code IN ('IAM_USER_CREATE','IAM_USER_READ','IAM_USER_UPDATE','IAM_USER_DELETE','IAM_USER_EXPORT','IAM_USER_IMPORT','IAM_ROLE_CREATE','IAM_ROLE_READ','IAM_ROLE_UPDATE','IAM_ROLE_DELETE','IAM_PERM_READ','IAM_PERM_ASSIGN','IAM_MENU_CREATE','IAM_MENU_READ','IAM_MENU_UPDATE','IAM_MENU_DELETE','IAM_ORG_CREATE','IAM_ORG_READ','IAM_ORG_UPDATE','IAM_ORG_DELETE','CFG_CONFIG_CREATE','CFG_CONFIG_READ','CFG_CONFIG_UPDATE','CFG_CONFIG_DELETE','CFG_NAMESPACE_CREATE','CFG_NAMESPACE_READ','CFG_NAMESPACE_UPDATE','CFG_NAMESPACE_DELETE','CFG_NAMESPACE_EXPORT','CFG_NAMESPACE_IMPORT','AUD_LOG_READ','NTF_TEMPLATE_CREATE','NTF_TEMPLATE_READ','NTF_TEMPLATE_UPDATE','NTF_TEMPLATE_DELETE','NTF_MESSAGE_READ','NTF_ANNOUNCEMENT_CREATE','NTF_ANNOUNCEMENT_PUBLISH','NTF_ANNOUNCEMENT_REVOKE','NTF_ANNOUNCEMENT_MANAGE_READ','FILE_UPLOAD','FILE_DOWNLOAD','FILE_DELETE','FILE_READ')
ON CONFLICT (role_id, permission_id) DO NOTHING;
