# WP-IAM-SECURITY-01 — FIX-B 实施报告（Session 撤销绑定与权限缓存：P0-3 / P0-4）

- **分支**：`fix/wp-iam-security-fix-b-session-cache`（base: `github/main` @ `282ac960`）
- **覆盖缺陷**：`IAM-P0-3`、`IAM-P0-4`
- **设计规格**：`docs/superpowers/specs/2026-12-02-wp-iam-security-fix-b-design.md`

## 1. 修复内容汇总

1. **Session 撤销归属与租户绑定（`IAM-P0-3`）**：
   - `services/iam-service/src/routes/auth.rs`：移除 `let _ = principal;`，将 `principal.user_id` 与 `principal.tenant_id` 传入 `AuthService::revoke_session` 与 `get_user_sessions`，并将越权映射为 `403 Forbidden`、不存在映射为 `404 Not Found`。
   - `services/iam-service/src/service/auth_svc.rs`：`revoke_session` 联表 `iam_refresh_tokens INNER JOIN iam_users` 校验归属与租户；不匹配直接返回 `IamError::PermissionDenied`；存在且匹配才执行 `UPDATE ... WHERE id = ? AND user_id = ?`。
2. **`PermEpochCache` 无碰撞键与 fail-closed 失效（`IAM-P0-4`）**：
   - `services/api-gateway/src/perm_epoch_cache.rs`：缓存键由 `u64` 彻底重构为无损 `String`（真实 `claims.sub`），新增容量上限保护与 `update_if_greater` / `invalidate` / `clear` 方法。
   - `services/api-gateway/src/middleware/mod.rs`：移除 `claims.sub.parse::<u64>().unwrap_or(0u64)`；Redis 查询 `get_perm_epoch` 失败时返回 `503 Service Unavailable`（fail-closed）且绝不写负缓存。
   - `services/api-gateway/src/perm_consumer.rs` & `main.rs`：收到 `iam.permission.changed` 补写 Redis 后立即同步更新本实例 `PermEpochCache`；RabbitMQ 断连重连后清空本地缓存强制回源。
3. **OpenAPI 同步**：同步更新 `services/iam-service/openapi.yaml`。

## 2. 本地验证结果

| 检查项 | 结果 |
| --- | --- |
| `iam_service` `session_revoke_idor_test`（MySQL + PostgreSQL 双库） | PASS (2/2) |
| `iam_service` lib 单测 + `pg_roundtrip_test` | PASS (32/32, 6/6) |
| `api_gateway` lib 单测（含非数字 nanoid 零碰撞/单调更新） | PASS (34/34) |
| `api_gateway` `perm_epoch_collision_test`（fake RESP Redis 端到端） | PASS (2/2) |
| `api_gateway` `blacklist_key_test` / `integration_test` / `middleware_test` / `routes_loader_test` | PASS (4/4, 6/6, 8/8, 6/6) |
| `check-service-standard` / `check-spec` / `check-db-naming` / `check-pg-migrations` / `check-tenant-scope` / `test-logic --check` | PASS |
| `cargo fmt --check` & `cargo clippy -p iam_service -p api_gateway --all-targets -- -D warnings` | PASS (0 warnings) |
