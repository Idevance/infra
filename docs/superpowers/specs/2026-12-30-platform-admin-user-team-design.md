# 平台管理员基础管理能力（用户 / 团队）— 2026-12-30

## 背景与目标

ai-pm-frontend 需要为平台管理员（`platform_admin`，跨租户）补充两项 infra 基础管理能力：

1. **用户管理**：列出全平台用户（跨租户），可协助重置密码、禁止/恢复登录。
2. **团队管理**：列出全平台租户（infra 中的「团队」= `iam_tenants`）。

既有缺口（infra）：

- `GET /iam/users` 的 `list` 固定 `tenant_id = 1`（`scope.tenant_id().unwrap_or(1)`），平台管理员无法跨租户列出用户；`UserResponse` 不含 `tenant_id`。
- 没有管理员代重置密码的 HTTP 端点（仅 `bin/reset-password.rs` CLI）。
- 没有 `GET /iam/tenants` 列表端点（仅 `POST /iam/tenants` 注册）。

## 端点变更（IAM，均要求平台管理员）

| 端点 | 方法 | 权限 | 说明 |
|---|---|---|---|
| `/iam/users` | GET | `IAM_USER_READ`（既有） | `CrossTenant` scope 时跨租户列出；新增可选 `tenant_id` 过滤（仅跨租户生效）；`status`/`keyword` 过滤对列表与总数一致生效；`UserResponse` 新增 `tenant_id` |
| `/iam/users/{user_id}/reset-password` | POST | platform_admin + `IAM_USER_UPDATE` | 管理员代设新密码：body `{ new_password?: string }`；省略则服务端生成 24 位随机密码并在响应返回一次；响应 `{ user_id, new_password, generated }`；同事务撤销全部 refresh token + 入队 `iam.permission.changed`，commit 后写 Redis `perm_epoch` |
| `/iam/users/{user_id}` | PUT | `IAM_USER_UPDATE`（既有） | 禁止登录/恢复登录：`status = "disabled"` / `"active"`（既有语义，已撤销 token + perm_epoch） |
| `/iam/tenants` | GET | platform_admin + `IAM_TENANT_READ`（新增） | 分页/关键字/状态过滤列出所有租户：`{ items: TenantResponse[], total, page, size }` |

## 契约与迁移

- `contracts/permissions.yaml` 新增 `IAM_TENANT_READ`（`IAM_TENANT_` 前缀自动归为 platform-only，不授予 `tenant_admin`）。
- 新增迁移 `V014__tenant_read_permission.sql`（MySQL + PostgreSQL）：幂等插入 `IAM_TENANT_READ` 并绑定 `role-platform-admin-seed`。
- OpenAPI（utoipa 生成）与 `sdk/iam-services` 类型同步更新。

## 前端（ai-pm-frontend）

- infra-contracts provider snapshot 同步（permissions / openapi / sdk-types）。
- infra-sdk iam 增补 `users.resetPassword`、`tenants.page` 与相关类型。
- 管理组新增 `/admin/users`（用户管理）与 `/admin/teams`（团队管理）两个页面，仅 `platform_admin` 角色可见；无权限时页面呈现受限态。