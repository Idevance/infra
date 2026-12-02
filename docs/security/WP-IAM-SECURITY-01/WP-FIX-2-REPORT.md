# WP-RELEASE-FIX-2 实施报告 — Audit / Prue / Notification / IAM-Internal 多租户隔离闭环

- **分支**：`fix/wp-release-fix-2-tenant-isolation`（base: `github/main` @ `8eec27f4`）
- **覆盖缺陷**：`TEN-P0-1`、`TEN-P0-2`、`TEN-P1-2`、`TEN-P1-3`、`TEN-P1-4`
- **设计规格**：`docs/superpowers/specs/2026-12-02-wp-release-fix-2-tenant-isolation-design.md`

## 1. 修复内容汇总

1. **`audit-service`（`TEN-P0-1`）**：
   - 新增 MySQL + PostgreSQL 双库迁移 `V002__add_tenant_id.sql` 与哨兵表 `audit_migration_v002_applied`，为 4 张审计表添加 `tenant_id BIGINT NOT NULL DEFAULT 1` 及租户时间索引。
   - `SqlAuditEventStore::persist` 持久化 `env.tenant_id`。
   - `GET /audit/operation`、`GET /audit/login` 强制校验 `AUD_LOG_READ` + `TenantScope` 隔离；修复 `page == 0` 下溢 panic（`page.max(1)`）。
   - `GET /audit/export/compliance/*` 强制校验 `AUD_LOG_EXPORT` + `TenantScope` 隔离。
   - `retention` 写端点（PUT `/policy`、POST `/cleanup`）收紧为仅平台管理员（`cross_tenant && tenant_id == 1 && has_role("platform_admin")`）；读端点校验 `AUD_LOG_READ`。
2. **`prue_backend`（`TEN-P0-2`）**：
   - `require_menu_admin` 收紧为仅平台管理员（禁止单租户 `tenant_admin` 与 `service` 令牌改写全局动态路由）。
   - 读端点 `/get-async-routes`、`/pure/menu-configs`、`/pure/menu-configs/{id}` 补齐 `Principal` 提取（列表/详情要求 `IAM_MENU_READ` 或平台管理员）。
3. **`notification-service`（`TEN-P1-3`）**：
   - `WsHub` 通道键升级为 `(tenant_id, user_id)`，`ws.rs` 绑定已验签 `principal.tenant_id`，`announcement_events.rs` 按 `env.tenant_id` 路由（无有效 `tenant_id` 拒绝推送）。
   - `db.rs::resolve_users_by_scopes` 对 `ScopeType::User` 检查 `ntf_user_projection` 阻断跨租户用户注入。
4. **`iam-service`（`TEN-P1-2`、`TEN-P1-4`）**：
   - `/iam/internal/users/*` 将 `?tenant_id=` 与已验签 Service JWT 的 `tid`/`ct` 强制绑定（单租户跨租户查询返回 403）。
   - `AuthService::record_login_failure` 接收并持久化真实 `tenant_id` 至 `iam_login_logs` 与 outbox，消除硬编码 `"1"`。
5. **OpenAPI 同步**：同步更新 `audit-service`、`prue_backend`、`iam-service` 的 `openapi.yaml`。
