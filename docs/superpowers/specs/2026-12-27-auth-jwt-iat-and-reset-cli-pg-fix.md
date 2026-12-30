# 2026-12-27 — 认证 JWT 补 `iat` 与 reset-password CLI PG 解码修复

状态：已实施（随本 spec 同 commit 提交）
来源：DEV-TASK-170 React 认证实施在 alpha（10.1.1.20）实测发现（dev-ai-om `result/DEV-TASK-170/IMPLEMENTATION-DELIVERY-2026-12-27.md` 附录），Owner 指令"infra 一起 fix"。

## 缺陷 1：登录 JWT 缺 `iat` → perm_epoch 全量拒绝（P1）

**现象**：任意权限变更（改密/角色变更/refresh 重放撤销）给用户盖 `perm_epoch`（Redis，15 分钟 TTL）后，该用户**所有业务端点**返回 401 `permissions changed, re-authenticate`，直至 TTL 过期——期间重新登录也一样。Vue 前端同样受影响。

**根因**：`token-service/src/issuer.rs` 四个签发方法（access/user/refresh/resource）均未设 `issued_at`；网关 `api-gateway/src/middleware/mod.rs` 以 `claims["iat"].as_i64().unwrap_or(0)` 解码，`is_revoked(epoch, 0)` 恒真。

**修复**：四个签发方法统一补 `claims.issued_at = Some(Self::now())`（jwt_simple 序列化为 `iat`）。回归测试 `every_issuance_path_stamps_iat` 对全部四条路径验签并断言 iat 存在。附带更新 `routes/refresh.rs` 中已过时的 "iat 不存在" 注释（代码本就用 `exp - now`，行为不变）。

**影响面**：新签发 token 立即合规；存量的无 iat token 在其剩余 TTL 内对 perm_epoch 检查仍会 401（最长 15 分钟，自然过渡）。旧部署的网关收到新 token 无需升级（iat 为多余 claim 不影响旧网关解析）。

## 缺陷 2：`iam_reset_password` CLI 在 PG 部署不可用（P2，运维兜底失效）

**现象**：容器内执行即失败：`mismatched types; Rust type String ... not compatible with SQL type INT8`。

**根因**：`SELECT id, tenant_id` 按 `(String, String)` 解码，而 `tenant_id` 列在 PG/MySQL 均为 BIGINT/INT8。

**修复**：解码元组改为 `(String, i64)`，输出格式化不变。

## 验证

- `cargo test -p token_service --lib`：127 passed（含新回归测试）
- `cargo check -p iam_service --bins`：通过（CLI 编译）
- `rustfmt --check`（三个改动文件）：干净；`cargo clippy -p token_service --lib -- -D warnings`：干净
- 部署级验证（新镜像上线后）：登录 → 立即 `GET /v1/iam/users/me` 200，无需等 perm_epoch TTL
