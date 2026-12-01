# WP-1C-01 阶段 A：token-service 现状分析与最小接口设计

## 1. 现状盘点（仅限 `services/token-service`）

### 1.1 SQL 访问点与业务代码映射

| 业务域 | Service 文件 | 表名 | 现有 SQL 与语义 | 路由调用方 |
|---|---|---|---|---|
| `revoke` | `src/service/revoke_svc.rs` | `token_revoked_jtis` | `INSERT`（重复键幂等返回 `Ok(())`）；`SELECT COUNT(*) ... WHERE jti = ? AND expires_at > NOW()` | `src/routes/revoke.rs::handle_revoke` |
| `refresh_marker` | `src/service/refresh_svc.rs` | `token_refresh_markers` | `INSERT`（重复键幂等返回 `Ok(())`）；`SELECT COUNT(*) ... WHERE jti = ? AND expires_at > NOW()` | `src/routes/refresh.rs::handle_refresh` |
| `auth_code` | `src/service/auth_code_svc.rs` | `token_auth_codes` | `INSERT`（重复 PK 幂等返回 `Ok(())`）；原子两步 `UPDATE ... SET consumed_at = NOW() WHERE code = ? AND consumed_at IS NULL AND expires_at > NOW()` + `SELECT user_id` | `src/routes/access.rs::handle_authorization_code` |

说明：`src/store/mysql.rs` 当前为空占位文件；三项业务均无显式多语句事务（单条 SQL 原子性或两步原子 `UPDATE` 抢占）。

### 1.2 现有相关测试与数据库依赖

| 测试文件 | 用例数 | DB 依赖 | 说明 |
|---|---:|---|---|
| `tests/revoke_test.rs` | 4 | MySQL (`spawn_mysql`) | 含 1 个 `sleep(2s)` 过期测试 |
| `tests/refresh_marker_test.rs` | 3 | MySQL (`spawn_mysql`) | 创建/幂等/未标记查询 |
| `tests/auth_code_test.rs` | 5 | MySQL (`spawn_mysql`) | 含 1 个 `sleep(2s)` 过期测试 + 1 个 `tokio::join!` 并发消费测试 |
| `tests/integration_test.rs` | 1+ | MySQL (`spawn_mysql`) | 端到端调用 `auth_code_svc` / `refresh_svc` / `revoke_svc` |
| `tests/pg_roundtrip_test.rs` | 1+ | PostgreSQL | 双方言验证（`--features postgres`） |
| `tests/client_credentials_test.rs` | 1+ | MySQL (`spawn_mysql`) | 调用 `auth_code_svc::save` |

## 2. 最小接口设计

### 2.1 `TokenStore` trait（6 个最小必要方法）

```rust
#[async_trait]
pub trait TokenStore: Send + Sync {
    async fn revoke_jti(&self, jti: &str, ttl_sec: i64) -> Result<(), TokenStoreError>;
    async fn is_jti_revoked(&self, jti: &str) -> Result<bool, TokenStoreError>;

    async fn mark_refresh_jti(&self, jti: &str, ttl_sec: i64) -> Result<(), TokenStoreError>;
    async fn is_refresh_jti_marked(&self, jti: &str) -> Result<bool, TokenStoreError>;

    async fn save_auth_code(&self, code: &str, user_id: &str, ttl_sec: i64) -> Result<(), TokenStoreError>;
    async fn consume_auth_code(&self, code: &str) -> Result<Option<String>, TokenStoreError>;
}
```

### 2.2 关键设计约束

- **错误语义**：`TokenStoreError` 封装 `Database(sqlx::Error)` 与 `Backend(String)`，保留 `sqlx::Error` 原始语义与 `is_duplicate_key` 幂等映射；原有 `&DbPool` 签名全部保留并委托给 `SqlTokenStore`。
- **测试可见性方案（方案 B：显式 `test-kit` feature）**：
  - `Cargo.toml` 新增 `test-kit = []`（不加入 `default`）。
  - `InMemoryTokenStore` 与 `ManualClock` 仅在 `#[cfg(any(test, feature = "test-kit"))]` 下编译，不污染生产默认 API，不修改根 `Cargo.toml`。
  - 独立 integration tests 通过 `required-features = ["test-kit"]` 导入 `InMemoryTokenStore` 与 `ManualClock`。
- **范围边界**：严格限定在 `services/token-service/`，不触碰 IAM、Notification、其他服务或 CI 全局矩阵。
