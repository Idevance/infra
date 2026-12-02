# WP-IAM-SECURITY-01 FIX-C 设计规格：Token 类型隔离、原子防重放与有效撤销链（P0-5 / P0-8）

- **日期**：2026-12-02
- **关联缺陷**：`IAM-P0-5`、`IAM-P0-8`

## 1. 目标

1. 严格区分 Access / Refresh / Resource / Service Token，彻底杜绝跨类型混用：
   - Refresh Token 与 Resource Token 绝不可访问业务 API（Gateway 与 `digua_jwt_ctx::Principal` 双重拦截 401）。
   - Service JWT（`purpose == "service"`）绝不可访问公网 Gateway 用户 API，也不可进入 `/tokens/refresh`。
   - Access Token 与 Resource Token 绝不可提交给 `/tokens/refresh` 兑换新 Refresh Token。
2. Refresh Token 原子轮换与 fail-closed 重放保护：
   - 新增 `TokenStore::try_mark_refresh_jti` 利用 `token_refresh_markers` 主键唯一约束单步原子抢占（MySQL 23000 / PostgreSQL 23505 均视为重放 401）。
   - 检查 `is_jti_revoked` 与 `try_mark_refresh_jti` 遇存储异常均返回 `503 Service Unavailable`（彻底移除 `unwrap_or(false)` 与 `let _ =`）。
   - 补齐 OAuth Client 的 `status == "active"`、`expires_at` 与 `grant_types` 校验。
3. 关闭公开撤销接口并打通生产验证链：
   - 移除 `token.router.toml` 中 `/v1/tokens/revoke` 的 `public = true`。
   - `/tokens/revoke` 强制认证（`Principal`）与所有权/管理员/受信任服务授权校验（跨用户 403）。
   - 撤销同时写入 DB `token_revoked_jtis`（被 `/tokens/refresh` 消费）和共享 `TokenBlacklistService`（Redis `{prefix}blacklist:{jti}`，被 Gateway 消费）；存储失败返回 503。
   - Gateway 黑名单查询遇后端故障改为 fail-closed（503）。

## 2. 验证计划

- 必测负向场景（任务 §5）：
  - #6 Refresh Token 调用业务 API（Gateway + `Principal` 均返回 401）。
  - #7 Access Token 调用 Refresh API（`/tokens/refresh` 返回 401）。
  - #8 Service JWT 调用用户 Refresh API 与 Gateway 用户 API（均返回 401）。
  - #9 重复使用旧 Refresh Token（原子拒绝 401，包括并发与 MySQL/PG 双库）。
  - #10 存储 / Redis 不可用时重放检测与黑名单校验 fail-closed（返回 503）。
  - #17 Token 撤销后再次访问业务接口（Gateway 返回 401）与 Refresh 接口（返回 401）；未认证/跨用户调用撤销接口返回 401/403。
