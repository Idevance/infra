# WP-IAM-SECURITY-01 — FIX-C 实施报告（Token 安全：P0-5 / P0-8）

- **分支**：`fix/wp-iam-security-fix-c-token-security`（base: `github/main` @ `282ac960`）
- **覆盖缺陷**：`IAM-P0-5`、`IAM-P0-8`
- **设计规格**：`docs/superpowers/specs/2026-12-02-wp-iam-security-fix-c-design.md`

## 1. 修复内容汇总

1. **Token 类型严格隔离（`IAM-P0-5`）**：
   - `libs/jwt-ctx/src/principal.rs`：`Principal::from_claims` 拒绝 `scope ∈ {refresh, resource}` 的令牌（新增 `InvalidTokenType`，401）——Refresh/Resource Token 在所有下游微服务的 `Principal` 提取层失效。
   - `services/api-gateway/src/middleware/mod.rs`：公网网关仅接受用户访问令牌（`scope == "access"` 且 `purpose != "service"`），Refresh / Resource / Service JWT 一律 401。
   - `services/token-service/src/routes/refresh.rs`：`decode_refresh_token_multi` 强制 `scope == "refresh"`、拒绝 `purpose == "service"`、要求非空 `sub` 与非空 `jti`；补齐 OAuth client `status == "active"`、`expires_at`、`grant_types ⊇ refresh_token` 校验。
2. **原子 Refresh 防重放与 fail-closed（`IAM-P0-5`）**：
   - `TokenStore` 新增 `try_mark_refresh_jti`：利用 `token_refresh_markers` 主键唯一约束单步原子抢占（MySQL 23000 / PostgreSQL 23505 → `Ok(false)` 重放拒绝；其余错误向上传播）。`InMemoryTokenStore` 与 `SqlTokenStore`（MySQL/PG 双方言）同语义实现。
   - `handle_refresh`：撤销检查 `is_jti_revoked` 与原子抢占 `try_mark_refresh_jti` 全部 fail-closed（存储错误 → 503），彻底移除 `unwrap_or(false)` 与 `let _ =`。
   - **附带根因修复**：`issue_refresh_token` 不签发 `iat`（`claims.issued_at` 恒 None → `info.iat = 0`），原 `ttl = exp - iat` 实为绝对时间戳（≈1.8e9 秒），marker INSERT `expires_at` 溢出到 2083 年被 MySQL 1292 拒绝——原代码 `let _ =` 一直静默吞掉此失败（重放保护在生产上从未生效）。已改为 `ttl = exp - now`（剩余寿命）。
3. **关闭公开撤销接口并打通生产撤销链（`IAM-P0-8`）**：
   - `services/api-gateway/config/routes/token.router.toml`：移除 `/v1/tokens/revoke` 的 `public = true`（新增路由表负向断言测试）。
   - `services/token-service/src/routes/revoke.rs`：强制 `Principal` 认证；授权 = 本人 `jti` 自撤 / 平台管理员（`tenant_id == 1` + `platform_admin`）/ 受信任内部服务（`iam-service` 或 grant 管理清单）；越权 403、匿名 401。
   - 撤销双写：DB `token_revoked_jtis`（`/tokens/refresh` 现在消费）+ 共享 `TokenBlacklistService`（Redis `{prefix}blacklist:{jti}`，Gateway 现在消费）；`TokenServerState.blacklist` 为 `Option`，未配置 Redis 时 `/tokens/revoke` 返回 503 fail-closed，绝不假装撤销成功。
   - `services/api-gateway/src/middleware/mod.rs`：Gateway 黑名单查询故障从 fail-open 改为 fail-closed（503）。

## 2. 本地验证结果（双库 + 三层负向测试）

| 检查项 | 结果 |
| --- | --- |
| `digua_jwt_ctx` `token_type_security_test`（Principal 拒绝 refresh/resource） | PASS (1/1) |
| `api_gateway` `token_security_test`（fake RESP Redis：三类型 401、撤销生效 401、黑名单故障 503、`/v1/tokens/revoke` 非公开断言） | PASS (3/3) |
| `token_service` `token_security_fix_c_test`（InMemory 全链路：#7/#8/#9/#10/#17） | PASS (1/1) |
| `token_service` `mysql_atomic_refresh_replay_protection` / `postgres_atomic_refresh_replay_protection`（双库并发原子防重放） | PASS (1/1, 1/1) |
| 既有回归：`refresh_tenant_binding_test`(5) / `revoke_test`(4) / `refresh_marker_test`(3) / `client_credentials_test`(7) / `refresh.rs` 内嵌单测 / `token_service` lib 126 单测 / `pg_roundtrip_test`(9) | PASS |
| `api_gateway` lib 32 单测 + `routes_loader_test`(6) / `middleware_test`(8) / `integration_test`(6) / `blacklist_key_test`(4) | PASS |
| `check-service-standard` / `check-spec` / `check-db-naming` / `check-pg-migrations` / `check-tenant-scope` / `test-logic --check` | PASS |
| `cargo fmt --check` & `cargo clippy -p digua_jwt_ctx -p api_gateway -p token_service --all-targets -- -D warnings` | PASS (0 warnings) |
