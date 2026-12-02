# WP-RELEASE-FIX-2 设计规格：Audit / Prue / Notification / IAM-Internal 多租户隔离闭环

- **日期**：2026-12-02
- **覆盖缺陷**：`TEN-P0-1`、`TEN-P0-2`、`TEN-P1-2`、`TEN-P1-3`、`TEN-P1-4`

## 1. 目标

1. **`audit-service`（`TEN-P0-1`）**：
   - 新增 MySQL + PostgreSQL 双库迁移 `V002__add_tenant_id.sql`，为 4 张审计表（`audit_operation_logs`、`audit_login_logs`、`audit_api_access_logs`、`audit_events`）添加 `tenant_id BIGINT NOT NULL DEFAULT 1` 及租户时间索引。
   - `SqlAuditEventStore::persist` 持久化 `env.tenant_id`（不再丢弃）。
   - `GET /audit/operation`、`GET /audit/login` 强制校验 `AUD_LOG_READ` + `TenantScope` 租户隔离；修复 `page == 0` 下溢 panic（`page.max(1)`）。
   - `GET /audit/export/compliance/*` 强制校验 `AUD_LOG_EXPORT` + `TenantScope` 租户隔离。
   - `retention` 写操作（`/policy` PUT、`/cleanup` POST）收紧为仅平台管理员（`cross_tenant && tenant_id == 1 && has_role("platform_admin")`），禁止单租户 `admin` 删全局日志；读操作（`/stats`、`/policy` GET）校验 `AUD_LOG_READ`。
2. **`prue_backend`（`TEN-P0-2`）**：
   - 全局菜单写操作（创建/更新/删除/发布/克隆）收紧为仅平台管理员（`!has_role("service") && cross_tenant && tenant_id == 1 && has_role("platform_admin")`），禁止单租户 `tenant_admin` 改写全局动态路由。
   - 读操作（`/get-async-routes`、`/pure/menu-configs`、`/pure/menu-configs/{id}`）补齐 `Principal` 鉴权（列表/详情要求 `IAM_MENU_READ` 或平台管理员）。
3. **`notification-service`（`TEN-P1-3`）**：
   - `WsHub` 通道键升级为 `(tenant_id: i64, user_id: String)`，消除跨租户 WS 推送注入。
   - `ScopeType::User` 在 `resolve_users_by_scopes` 中校验跨租户投影防越权：若目标 `user_id` 在 `ntf_user_projection` 中归属其他租户则坚决剔除。
4. **`iam-service`（`TEN-P1-2`、`TEN-P1-4`）**：
   - `/iam/internal/users/*` 对携带单租户 `principal.tenant_id > 0 && !principal.cross_tenant` 的服务调用强制校验查询参数 `tenant_id == principal.tenant_id`（禁止跨租户覆盖，不匹配返回 403）；`/internal/users/{id}/claims` 仅允许 `token-service` 或 `cross_tenant` 跨租户解析。
   - `AuthService::record_login_failure` 接收真实 `tenant_id` 写入 `iam_login_logs` 与 outbox `envelope.with_tenant_id(...)`，消除硬编码 `"1"`。
