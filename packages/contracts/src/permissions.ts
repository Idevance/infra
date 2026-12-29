// Auto-generated from contracts/permissions.yaml
// DO NOT EDIT MANUALLY

export type PermissionCode =
  | 'IAM_USER_CREATE'
  | 'IAM_USER_READ'
  | 'IAM_USER_UPDATE'
  | 'IAM_USER_DELETE'
  | 'IAM_USER_EXPORT'
  | 'IAM_USER_IMPORT'
  | 'IAM_ROLE_CREATE'
  | 'IAM_ROLE_READ'
  | 'IAM_ROLE_UPDATE'
  | 'IAM_ROLE_DELETE'
  | 'IAM_PERM_READ'
  | 'IAM_PERM_ASSIGN'
  | 'IAM_MENU_CREATE'
  | 'IAM_MENU_READ'
  | 'IAM_MENU_UPDATE'
  | 'IAM_MENU_DELETE'
  | 'IAM_ORG_CREATE'
  | 'IAM_ORG_READ'
  | 'IAM_ORG_UPDATE'
  | 'IAM_ORG_DELETE'
  | 'IAM_TENANT_CREATE'
  | 'IAM_TENANT_READ'
  | 'CFG_CONFIG_CREATE'
  | 'CFG_CONFIG_READ'
  | 'CFG_CONFIG_UPDATE'
  | 'CFG_CONFIG_DELETE'
  | 'CFG_CONFIG_REVEAL'
  | 'CFG_NAMESPACE_CREATE'
  | 'CFG_NAMESPACE_READ'
  | 'CFG_NAMESPACE_UPDATE'
  | 'CFG_NAMESPACE_DELETE'
  | 'CFG_NAMESPACE_EXPORT'
  | 'CFG_NAMESPACE_IMPORT'
  | 'AUD_LOG_READ'
  | 'AUD_LOG_EXPORT'
  | 'NTF_TEMPLATE_CREATE'
  | 'NTF_TEMPLATE_READ'
  | 'NTF_TEMPLATE_UPDATE'
  | 'NTF_TEMPLATE_DELETE'
  | 'NTF_MESSAGE_READ'
  | 'NTF_ANNOUNCEMENT_CREATE'
  | 'NTF_ANNOUNCEMENT_PUBLISH'
  | 'NTF_ANNOUNCEMENT_REVOKE'
  | 'NTF_ANNOUNCEMENT_MANAGE_READ'
  | 'FILE_UPLOAD'
  | 'FILE_DOWNLOAD'
  | 'FILE_DELETE'
  | 'FILE_READ'
  | 'SYS_SETTING_READ'
  | 'SYS_SETTING_UPDATE'
  | 'TOKEN_BOOTSTRAP_READ'
  | 'TOKEN_BOOTSTRAP_CREATE'
  | 'TOKEN_BOOTSTRAP_UPDATE'
  | 'TOKEN_BOOTSTRAP_DELETE'
  | 'TOKEN_SERVICE_JWT_GRANT_READ'
  | 'TOKEN_SERVICE_JWT_GRANT_CREATE'
  | 'TOKEN_SERVICE_JWT_GRANT_UPDATE'
  | 'TOKEN_SERVICE_JWT_GRANT_DELETE'
;

export const PermissionDescriptions: Record<PermissionCode, string> = {
  'IAM_USER_CREATE': '创建用户',
  'IAM_USER_READ': '查看用户',
  'IAM_USER_UPDATE': '编辑用户',
  'IAM_USER_DELETE': '删除用户',
  'IAM_USER_EXPORT': '导出用户',
  'IAM_USER_IMPORT': '导入用户',
  'IAM_ROLE_CREATE': '创建角色',
  'IAM_ROLE_READ': '查看角色',
  'IAM_ROLE_UPDATE': '编辑角色',
  'IAM_ROLE_DELETE': '删除角色',
  'IAM_PERM_READ': '查看权限',
  'IAM_PERM_ASSIGN': '分配权限',
  'IAM_MENU_CREATE': '创建菜单',
  'IAM_MENU_READ': '查看菜单',
  'IAM_MENU_UPDATE': '编辑菜单',
  'IAM_MENU_DELETE': '删除菜单',
  'IAM_ORG_CREATE': '创建部门',
  'IAM_ORG_READ': '查看部门',
  'IAM_ORG_UPDATE': '编辑部门',
  'IAM_ORG_DELETE': '删除部门',
  'IAM_TENANT_CREATE': '注册租户',
  'IAM_TENANT_READ': '查看租户',
  'CFG_CONFIG_CREATE': '创建配置项',
  'CFG_CONFIG_READ': '查看配置项',
  'CFG_CONFIG_UPDATE': '编辑配置项',
  'CFG_CONFIG_DELETE': '删除配置项',
  'CFG_CONFIG_REVEAL': '查看敏感配置项明文',
  'CFG_NAMESPACE_CREATE': '创建配置命名空间',
  'CFG_NAMESPACE_READ': '查看配置命名空间',
  'CFG_NAMESPACE_UPDATE': '编辑配置命名空间',
  'CFG_NAMESPACE_DELETE': '删除配置命名空间',
  'CFG_NAMESPACE_EXPORT': '导出命名空间配置',
  'CFG_NAMESPACE_IMPORT': '导入命名空间配置',
  'AUD_LOG_READ': '查看审计日志',
  'AUD_LOG_EXPORT': '导出审计日志',
  'NTF_TEMPLATE_CREATE': '创建通知模板',
  'NTF_TEMPLATE_READ': '查看通知模板',
  'NTF_TEMPLATE_UPDATE': '编辑通知模板',
  'NTF_TEMPLATE_DELETE': '删除通知模板',
  'NTF_MESSAGE_READ': '查看站内信',
  'NTF_ANNOUNCEMENT_CREATE': '创建公告',
  'NTF_ANNOUNCEMENT_PUBLISH': '发布公告',
  'NTF_ANNOUNCEMENT_REVOKE': '撤销公告',
  'NTF_ANNOUNCEMENT_MANAGE_READ': '查询本租户全部公告（管理视图）',
  'FILE_UPLOAD': '上传文件',
  'FILE_DOWNLOAD': '下载文件',
  'FILE_DELETE': '删除文件',
  'FILE_READ': '查看文件列表与详情',
  'SYS_SETTING_READ': '查看系统设置',
  'SYS_SETTING_UPDATE': '编辑系统设置',
  'TOKEN_BOOTSTRAP_READ': '查看 bootstrap token 元数据（不含明文）',
  'TOKEN_BOOTSTRAP_CREATE': '创建 bootstrap token',
  'TOKEN_BOOTSTRAP_UPDATE': '轮换 / 启停 bootstrap token',
  'TOKEN_BOOTSTRAP_DELETE': '删除 bootstrap token',
  'TOKEN_SERVICE_JWT_GRANT_READ': '查看 Service JWT audience 授权关系',
  'TOKEN_SERVICE_JWT_GRANT_CREATE': '创建 Service JWT audience 授权关系',
  'TOKEN_SERVICE_JWT_GRANT_UPDATE': '启用 / 禁用 Service JWT audience 授权关系',
  'TOKEN_SERVICE_JWT_GRANT_DELETE': '删除 Service JWT audience 授权关系',
};