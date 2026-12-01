# WP-1C-01 架构说明与后续横向改造建议

## 1. 架构说明

### 1.1 分层结构

```
routes/{revoke,refresh,access}.rs
        │
        ▼
service/{revoke_svc,refresh_svc,auth_code_svc}.rs
   ├── *_with_store<S: TokenStore + ?Sized>(store: &S, ...)   ← 业务逻辑核心入口
   └── legacy(&DbPool, ...)                                   ← 零破坏兼容层，委托 SqlTokenStore
        │
        ▼
store/mod.rs
   ├── trait TokenStore (6 个最小方法)
   ├── trait Clock / SystemClock
   └── enum TokenStoreError { Database(sqlx::Error), Backend(String) }
        ├── store/mysql.rs::SqlTokenStore                     ← 生产实现（MySQL / PostgreSQL 双方言）
        └── store/in_memory.rs::InMemoryTokenStore            ← 仅 #[cfg(any(test, feature = "test-kit"))]
            + ManualClock（零 sleep 确定性 TTL 控制）
```

### 1.2 关键边界决策

1. **最小接口原则**：`TokenStore` 仅抽象本次纵切的 3 个 ephemeral token 状态域（6 个方法），不强行抽象 `oauth_clients`、`bootstrap_tokens`、`service_jwt_grants` 等含复杂事务/锁/审计逻辑的域。
2. **`test-kit` feature 隔离（方案 B）**：
   - `Cargo.toml` 定义 `test-kit = []`，**不加入 `default` feature**，生产构建不编译 `InMemoryTokenStore` / `ManualClock`。
   - 独立 integration test 通过 `required-features = ["test-kit"]` 显式引入，规避 Rust integration tests 无法访问库 crate `#[cfg(test)]` 模块的限制，同时无需新增 workspace crate 或修改根 `Cargo.toml`。
3. **语义一致性**：
   - 重复键插入：`InMemoryTokenStore` 与 `SqlTokenStore` 均保持「已有记录不变、返回 `Ok(())`」的幂等语义。
   - TTL 过期边界：双方均采用严格 `expires_at > now`（`ttl <= 0` 或 `now == expires_at` 即视为过期）。
   - 原子一次性消费：`InMemoryTokenStore` 在单把 `Mutex` 内检查 `consumed_at.is_none() && expires_at > now` 并写入 `consumed_at`，与 SQL `UPDATE ... WHERE consumed_at IS NULL AND expires_at > NOW()` 保持一致。

## 2. 后续 IAM / Notification 横向改造建议（暂不实施，待 WP-1C-01 复审）

1. **优先选择低事务复杂度的状态域**：
   - `notification-service`：优先抽取公告/通知读模型与已读标记的最小 `NotificationStore` trait，保留 SQL 迁移与复杂查询的真实 MySQL 回归。
   - `iam-service`：优先抽取会话/邀请码/密码重置 token 等类似 ephemeral 状态域；涉及多表事务（如注册 + 租户成员 + outbox 审计）的写路径继续保留真实 MySQL/PG 事务测试，不做过度抽象。
2. **复用同一套模式**：
   - 统一采用 `test-kit` feature 暴露 `InMemory*Store` + `ManualClock`；
   - 每个服务配套一份 `*_store_contract_test.rs`（双实现共享契约）与一份 `*_store_inmemory_test.rs`（纯 L2 业务测试）；
   - 严禁删除或弱化原有 MySQL/PG 集成测试。
