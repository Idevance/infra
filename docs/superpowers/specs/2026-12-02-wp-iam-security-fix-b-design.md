# WP-IAM-SECURITY-01 FIX-B 设计规格：Session 撤销绑定与权限缓存修复（P0-3 / P0-4）

- **日期**：2026-12-02
- **关联缺陷**：`IAM-P0-3`、`IAM-P0-4`

## 1. 目标

1. 修复 `DELETE /iam/auth/sessions/{session_id}` IDOR：强制绑定调用者 `user_id` 与 `tenant_id`，跨用户/跨租户撤销返回 `403 Forbidden`，不存在返回 `404 Not Found`。
2. 彻底消除 `api-gateway` `PermEpochCache` 的 `u64` Key-0 碰撞：改用真实 `claims.sub` 字符串键，增加容量上限保护。
3. 消除 `perm_epoch` 查询的 fail-open 与错误负缓存：Redis 异常时返回 `503 Service Unavailable` 且绝不写入 `None` 缓存。
4. `perm_consumer` 补写 Redis 后同步刷新本实例 `PermEpochCache`；RabbitMQ 断连重连后清空本地缓存强制回源。

## 2. 验证计划

- IAM 双库集成测试（MySQL + PostgreSQL）：
  - 本人撤销本人会话成功（204）且后续 refresh 失败。
  - 同租户其他用户撤销目标会话返回 403 且目标会话保持有效。
  - 跨租户用户撤销目标会话返回 403 且目标会话保持有效。
  - 撤销不存在的会话返回 404。
- Gateway 单元测试 + fake RESP Redis 集成测试：
  - 两个不同 `nanoid` 用户 ID（均非数字）在 `PermEpochCache` 与 `auth_middleware` 中完全隔离，无 Key-0 碰撞（降权用户不被正常用户缓存放行，正常用户不被降权用户连坐 401）。
  - Redis 故障时 `auth_middleware` 返回 503 fail-closed，且 Redis 恢复后不会命中脏负缓存。
  - `update_if_greater` / `invalidate` / `clear` 精确生效。
