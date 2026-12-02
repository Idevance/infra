# WP-IAM-SECURITY-01 — FIX-E 实施报告（Audience / 密钥管理 / JWKS / IAM Refresh / `check-spec.js`：P1-1 ~ P1-4）

- **分支**：`fix/wp-iam-security-fix-e-aud-jwks-spec`（base: `github/main` @ `282ac960`）
- **覆盖缺陷**：`IAM-P1-1`、`IAM-P1-2`、`IAM-P1-3`、`IAM-P1-4`
- **设计规格**：`docs/superpowers/specs/2026-12-02-wp-iam-security-fix-e-design.md`

## 1. 修复内容汇总

1. **Audience 隔离与标准 Claims 强化（`IAM-P1-1`）**：
   - `libs/common-jwt/src/verify.rs`：启用 `validation.validate_nbf = true` 并导出 `verify_token_with_issuer`。
   - `services/token-service/src/issuer.rs`：`issue_access_token` 统一签发 `aud = "coder-micro-services"`。
   - `services/token-service/src/routes/service_jwt.rs`：`req.ct == true` 仅允许白名单服务（`TOKEN_SERVICE_CROSS_TENANT_CALLERS`，默认仅 `["iam-service"]`），其余服务申领 `ct=true` 返回 `403 Forbidden`。
   - `services/api-gateway/src/middleware/mod.rs`：公网网关拒绝 `purpose == "service"` 及错误 `aud`（存在 `aud` 且不等于 `"coder-micro-services"`）的令牌（401）。
   - `services/prue_backend/src/routes/menu_configs.rs`：`require_menu_admin` 显式拒绝 `service` 角色令牌借 `ct=true` 绕过菜单管理权限。
2. **Token Service 高危管理接口调用方 `sub` Allowlist（`IAM-P1-2`）**：
   - `services/token-service/src/{config,lib,main}.rs` 及路由层为所有高危端点实施独立 fail-closed `canonical_owner` allowlist：
     - `/admin/keys*`：`TOKEN_SERVICE_KEY_ADMINS`（默认空 = fail-closed）
     - `/admin/oauth-clients*`、`/api-keys`、`/tokens/resource`：`TOKEN_SERVICE_OAUTH_CLIENT_ADMINS`（默认空 = fail-closed）
     - `/tokens/user-jwt`：`TOKEN_SERVICE_USER_JWT_CALLERS`（默认 `["iam-service"]`）
     - `/internal/bootstrap/*`：`TOKEN_SERVICE_BOOTSTRAP_CALLERS`（默认 `["iam-service"]`）
3. **JWKS 密钥轮换未知 `kid` 即时刷新（`IAM-P1-3`）**：
   - `libs/common-jwt/src/cache.rs`：新增 `get_async`（消除 `try_read()` 写锁竞态误拒）与 `get_or_refresh(kid)`（单飞互斥锁 + 冷却间隔 `DEFAULT_MIN_ON_DEMAND_REFRESH_INTERVAL = 5s`，防止随机 `kid` 引发刷新风暴 DoS）。
   - `libs/common-jwt/src/verify.rs`：`verify_token` 改用 `get_or_refresh` / `get_async`，全仓 6 服务立即获得轮换自愈能力。
4. **IAM Refresh 原子轮换/重放检测与改密撤销全会话（`IAM-P1-4`）**：
   - `services/iam-service/src/service/auth_svc.rs`：
     - `refresh` 改为单次使用原子轮换（条件 `UPDATE ... WHERE id = ? AND revoked = FALSE` + 签发全新 refresh token）；检测到复用或并发重放（`revoked == true` 或 `affected == 0`）时立即撤销该用户全部活跃会话并刷 `perm_epoch`。
     - `change_password` 事务内撤销全部 `iam_refresh_tokens`、写 `iam.permission.changed` outbox 并刷 `perm_epoch`。
   - `services/iam-service/src/routes/auth.rs`：`change_password` 补齐 `req.validate()`。
   - `services/iam-service/src/service/self_service.rs`：`reset_password` 补刷 `perm_epoch`。
5. **修复 `scripts/check-spec.js`、`contracts/error-codes.yaml` 与代码生成器（`IAM-P1-4`）**：
   - 恢复 `contracts/error-codes.yaml:174-185` 缺失的 6 个 `PMD_*` 键，升级 `contracts/codegen/gen-{rust,ts,rust-perms}.js` 改用 `js-yaml`，运行 `contracts-gen.js` 修复被污染的 `FILE_DELETE_4002`（Rust `codes.rs` & TS `error-codes.ts`）。
   - 重写 `scripts/check-spec.js` 使用 `js-yaml` 真解析、严格校验缩进键/重复键/非空计数/合法 HTTP 方法 `operationId`/合法 `kind`，并新增 `scripts/check-spec.test.js`。

## 2. 本地验证结果

| 检查项 | 结果 |
| --- | --- |
| `digua_common_jwt` 全部测试（含 `kid_on_demand_refresh_test` 冷却+单飞） | PASS (17/17) |
| `token_service` `admin_allowlist_and_aud_test` / `service_jwt_test` / `service_jwt_grant_test` / `ensure_grants_atomicity_test` / `bootstrap_fresh_deploy_test` / `api_key_auth_test` / `resource_token_auth_test` / `issuer_test` | PASS (全绿，含 MySQL & PostgreSQL) |
| `api_gateway` `audience_isolation_test` + lib 32 + 既有套件 | PASS |
| `iam_service` `refresh_rotation_fix_e_test`（MySQL + PostgreSQL 双库）+ `change_password_test` | PASS (2/2, 4/4) |
| `digua_common_error` / `prue_backend` lib 单测 | PASS (7/7, 8/8) |
| `node --test scripts/check-spec.test.js` & `scripts/check-spec.js` & `scripts/contracts-gen.js --check` | PASS (3/3) |
| `cargo fmt --check` & `cargo clippy` (`-D warnings`) & 全部仓库门禁 | PASS |
