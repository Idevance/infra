# WP-IAM-SECURITY-01 FIX-E 设计规格：Audience 隔离、Token Admin Allowlist、JWKS 即时刷新、IAM Refresh/改密与 `check-spec.js`（P1-1 ~ P1-4）

- **日期**：2026-12-02
- **关联缺陷**：`IAM-P1-1`、`IAM-P1-2`、`IAM-P1-3`、`IAM-P1-4`

## 1. 目标

1. **Audience 隔离与标准 Claims 强化（P1-1）**：
   - `libs/common-jwt/src/verify.rs`：启用 `validation.validate_nbf = true`，新增 `verify_token_with_issuer`。
   - `services/token-service/src/issuer.rs`：`issue_access_token` 统一签发 `aud = "coder-micro-services"`。
   - `services/token-service/src/routes/service_jwt.rs`：`req.ct == true` 仅允许白名单服务（默认 `["iam-service"]`，可由 `TOKEN_SERVICE_CROSS_TENANT_CALLERS` 配置），未授权服务申领 `ct=true` 返回 `403 Forbidden`。
   - `services/api-gateway/src/middleware/mod.rs`：拒绝携带错误 `aud`（存在 `aud` 且不等于 `"coder-micro-services"`）或 `purpose == "service"` 的令牌（401）。
   - `services/prue_backend/src/routes/menu_configs.rs`：拒绝错误 `aud` 的 `service-jwt` 绕过 `require_menu_admin`。
2. **Token Service 高危管理接口调用方 `sub` Allowlist（P1-2）**：
   - 全部高危接口按 canonical `sub` 实施独立 fail-closed allowlist：
     - `/admin/keys*` → `TOKEN_SERVICE_KEY_ADMINS`（默认空 = fail-closed）
     - `/admin/oauth-clients*`、`/api-keys`、`/tokens/resource` → `TOKEN_SERVICE_OAUTH_CLIENT_ADMINS`（默认空 = fail-closed）
     - `/tokens/user-jwt` → `TOKEN_SERVICE_USER_JWT_CALLERS`（默认 `["iam-service"]`）
     - `/internal/bootstrap/*` → `TOKEN_SERVICE_BOOTSTRAP_CALLERS`（默认 `["iam-service"]`）
3. **JWKS 密钥轮换未知 `kid` 即时刷新（P1-3）**：
   - `libs/common-jwt/src/cache.rs`：新增异步 `get_async`（消除 `try_read()` 写锁竞态）与 `get_or_refresh(kid)`（单飞互斥锁 + 冷却间隔 `min_refresh_interval` 默认 5s，防止随机 `kid` 触发刷新风暴 DoS）。
   - `libs/common-jwt/src/verify.rs`：改用 `cache.get_or_refresh(kid).await`。
4. **IAM Refresh 原子轮换、重放检测与改密撤销全会话（P1-4）**：
   - `AuthService::refresh`：原子 `UPDATE iam_refresh_tokens SET revoked = TRUE, revoked_at = NOW() WHERE id = ? AND revoked = FALSE`；命中已撤销或 `rows_affected == 0` 触发重放检测，立即撤销该用户全部活跃会话并刷 `perm_epoch`；成功则签发全新 refresh token 写入新行。
   - `routes/auth.rs::change_password` 补上 `req.validate()`；`AuthService::change_password` 撤销全部 `iam_refresh_tokens`、写 `iam.permission.changed` outbox 并刷 `perm_epoch`；`SelfService::reset_password` 同步补刷 `perm_epoch`。
5. **修复 `scripts/check-spec.js` 与 `contracts/error-codes.yaml`（P1-4）**：
   - 恢复 `contracts/error-codes.yaml:174-185` 缺失的 6 个 `PMD_*` 键并升级 `contracts/codegen/gen-{rust,ts,rust-perms}.js` 改用 `js-yaml`，重跑 `contracts-gen.js` 修复被污染的 `FILE_DELETE_4002`。
   - 重写 `scripts/check-spec.js` 使用 `js-yaml` 真解析、严格校验缩进键/重复键/非空计数/合法 HTTP 方法 `operationId`，并补充 `scripts/check-spec.test.js` 负向单测。
