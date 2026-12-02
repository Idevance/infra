# WP-1C-S5 audit 双小 Store 设计

**日期：** 2026-12-02
**分支：** `feat/wp1c-s5-audit-stores`（自 github/main `bd5722f8`）
**输入：** survey 02 §3.7、03 §9（upsert B）/§6 新发现（retention 字面量时间 C）、04 §1.5（audit 无事务）、任务书 S5
**范围：** `AuditEventStore`（persist 幂等 upsert）+ `OperationLogStore`（读 list/get/count + 保留期 COUNT 分档）；**DELETE 清理路径不迁**（`cleanup_sql` 字符串拼时间字面量 C 级 + cleanup.rs bind DELETE 留真库）

## 1. trait

```rust
pub trait AuditEventStore: Send + Sync {
    async fn persist(&self, env: &Envelope<serde_json::Value>) -> Result<(), AuditStoreError>; // 幂等 upsert 逐字
}
pub trait OperationLogStore: Send + Sync {
    async fn get_user_logs(&self, user_id: &str, limit: i64) -> Result<Vec<OperationLog>, _>;
    async fn get_by_id(&self, id: i64) -> Result<Option<OperationLog>, _>;
    async fn count(&self, user_id: Option<&str>, action: Option<&str>, resource: Option<&str>) -> Result<i64, _>; // total 语义：不含时间区间（历史行为）
    async fn query(&self, user_id: Option<&str>, action: Option<&str>, resource: Option<&str>,
                   start_time: Option<DateTime<Utc>>, end_time: Option<DateTime<Utc>>,
                   limit: i64, offset: i64) -> Result<Vec<OperationLog>, _>;
    async fn retention_counts(&self, warm: DateTime<Utc>, cold: DateTime<Utc>)
        -> Result<RetentionCounts, _>;  // get_stats 四分档（hot= ≥warm；warm= [cold,warm)；cold= <cold... 见 SQL 逐字）
}
```

- SQL 逐字迁 `consumer.rs`（双方言 upsert，`?::json` 保留）与 `services/audit.rs`/`cleanup.rs` 的 SELECT/COUNT。
- `consumer::persist` 委托 store；`HandlerError::Transient` 映射与 warn 日志原样。
- `parse_time_bound` 留 service（AppError::Validation 语义）；store 收已解析的 `DateTime<Utc>`。

## 2. 不迁清单（报告载明）

- `RetentionManager::cleanup_sql`（C 级：PG 会话时区敏感、绕过 bind）——不进 trait。
- `cleanup.rs cleanup_expired` / 后台任务的 DELETE——留真库。
- `pg_roundtrip_test`（persist 的 PG `ON CONFLICT` + `?::json` + 列形状）原样保留。

## 3. InMemory

- `AuditEventStore`：`Mutex<HashMap<Uuid, StoredEvent>>`；重复 event_id → 覆盖 received_at=now（镜像 ON DUPLICATE KEY UPDATE received_at 语义）。
- `OperationLogStore`：`Mutex<Vec<OperationLog>>`；过滤（精确等值）/时间区间/分页/分档 COUNT 镜像；`set_forced_error`。

## 4. 测试

- **contract 两臂**（InMemory + MySQL 1 库 1 迁移，新 `tests/common`）：persist 幂等（同 event_id 两次仍 1 行）、OperationLog 种子往返、过滤/分页、retention 分档。
- **inmemory**（零 DB）：upsert 幂等、查询过滤、分档边界、forced-error。
- 既有 `pg_roundtrip_test` / `models_test` / `login_risk_test` 零改动。
