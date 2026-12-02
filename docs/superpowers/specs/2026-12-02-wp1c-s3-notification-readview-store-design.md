# WP-1C-S3 notification 读视图 Store 设计

**日期：** 2026-12-02
**分支：** `feat/wp1c-s3-notification-readview`（自 github/main `bd5722f8`）
**输入：** survey 02 §3.8-3.9、03 §6/§9（NOW() 谓词 B / INSERT IGNORE·ON CONFLICT upsert B）、04 §5 白名单（publish/projection/welcome 全保留）、05 模板（TTL 域 → token 模板：Clock 全套）
**范围：** `db.rs:443-633` 读视图四方法抽 `AnnouncementReadStore`（SQL + InMemory）；rest_handler/tenant_security HTTP 用例保留

## 1. trait（`src/store/mod.rs` 新建）

```rust
pub trait AnnouncementReadStore: Send + Sync {
    async fn list_for_user(&self, user_id: &str, tenant_id: i64, pinned: Option<bool>,
        active: bool, page: u32, size: u32) -> Result<(Vec<Announcement>, i64), AnnouncementReadStoreError>;
    async fn mark_all_read(&self, user_id: &str, tenant_id: i64) -> Result<u64, _>;
    async fn mark_delivered_read(&self, ann_id: i64, user_id: &str, tenant_id: i64) -> Result<ReadOutcome, _>;
    async fn unread_count(&self, user_id: &str, tenant_id: i64) -> Result<i64, _>;
}
```

- `AnnouncementReadStoreError{Database(#[from] sqlx::Error), Backend(String)}`；`From<StoreError> for AppError`（`Database` → `AppError::Db`，`Backend` → `AppError::Internal` 脱敏）。
- `ReadOutcome` 自 `db.rs` 移入 store（db.rs `pub use` 保路径）。
- `Clock`/`SystemClock` 按 token 模板；`ManualClock` 在 in_memory。

## 2. SQL 实现（`src/store/sql.rs`，SQL 逐字）

- `list_for_user`：MySQL/PG 双 QueryBuilder 臂（`SELECT_COLS`/`FROM_JOINS`/`push_user_filters` 逐字迁入，含 COUNT==list 同谓词）；reads 回填（HashSet）原样。
- `mark_all_read`：MySQL `INSERT IGNORE ... SELECT` / PG `ON CONFLICT DO NOTHING` 双臂逐字。
- `mark_delivered_read`：`DELIVERED_ACCESSIBLE` 条件片段 + 先写（INSERT..SELECT）后判（COUNT）两步，逐字。
- `unread_count`：LEFT JOIN reads 反连接逐字。
- **时钟保持 DB 端 `NOW()` 字面量**（不改写为 bind——生产行为）；InMemory 用注入 Clock 计算同一谓词。SQL 会话时区已由 `init_pool_with` 锁 UTC，与 InMemory `Utc` 一致。

## 3. InMemory（`src/store/in_memory.rs`）

- `Mutex` 三容器：announcements（含 tenant/status/pinned/popover/expire_at/publish_at）、deliveries HashSet<(i64,user)>、reads HashSet<(i64,user)>；`Arc<dyn Clock>`；`set_forced_error`。
- list：JOIN 语义 = deliveries 交集；谓词 tenant+published+pinned?+active(expire)；`ORDER BY pinned DESC, publish_at DESC, id DESC`；reads 回填 `read` 字段；COUNT 同谓词。
- mark_delivered_read：单锁内等价「先写后判」三态（可访问且首次→NewlyRead；可访问且已读→AlreadyRead；不可访问→Inaccessible）。
- mark_all_read / unread_count：同谓词批量写/反连接计数。upsert 语义：首次 1、重复 0（双方言 affected 一致项）。
- 种子 API：`seed_announcement(...)` / `seed_delivery(ann_id, user_id)`。

## 4. 服务接线

`db.rs` 四方法签名不变（`AppResult`），内部 `SqlAnnouncementReadStore` 委托 + `From<StoreError> for AppError`；`read` 回填/分页 clamp（无 clamp，原样 offset 计算）逻辑全部随 SQL 迁移。

## 5. 测试计划

- **contract**（两臂，1 库 1 迁移）：种子数据集（published/expired/revoked/draft、跨租户、pinned/read 组合）共享；list 过滤+分页+read 回填、mark_delivered_read 三态、mark_all_read、unread_count。`expire_at` 取 `Utc::now()±1h` 相对时间（两臂 NOW() 语义对齐）。
- **inmemory**（零 DB 零 sleep）：ManualClock 推进 expire 边界（`expire_at > now` 严格不等式：`expire_at == now` 即过期）、upsert affected 语义（首次 1/重复 0）、排序 tie-break（id DESC）、forced-error、跨租户隔离。
- **保留**：publish/projection/welcome 白名单全族（survey 04 §5）；`rest_handler_test` 16 例与 `announcement_tenant_security_test`（HTTP+鉴权+FakeRedis 组合，不等价）；`pg_roundtrip_test` ON CONFLICT 真库保真。

## 6. 收口预期

rest_handler_test 读视图相关用例**不删**（HTTP 组合）；S3 收益 = Store 层承载读视图语义 + InMemory/contract 新测试层，后续业务测试可零 DB 驱动。建库次数变化如实记录于交付报告。
