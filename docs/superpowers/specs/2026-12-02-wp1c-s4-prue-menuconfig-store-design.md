# WP-1C-S4 prue MenuConfigStore（三方言试点）设计

**日期：** 2026-12-02
**分支：** `feat/wp1c-s4-prue-menuconfig-store`（自 github/main `bd5722f8`）
**输入：** survey 02 §3.13、03 §2/§6/§8（json 三方言表达式、三方言三时钟 C、publish 两语句事务 B）、04 §1.4/§5（publish 事务白名单）、05 模板
**范围：** `menu_config_svc.rs` SQL 层抽 `MenuConfigStore`（MySQL/PG/SQLite 三方言 SQL 逐字 + InMemory）；publish 事务保留在 SQL 实现内部（白名单，语义不变）

## 1. trait（`src/store/mod.rs` 新建）

```rust
pub struct MenuConfigRow { id, version, name, description, routes_json(String), routes_etag,
                           status, is_active, created_by, created_at, updated_at, published_at }
pub struct NewMenuConfig { id, version, name, description, routes_json(String), routes_etag, created_by }

pub trait MenuConfigStore: Send + Sync {
    async fn list(&self) -> Result<Vec<MenuConfigRow>, _>;            // deleted_at IS NULL ORDER BY version DESC
    async fn get(&self, id: &str) -> Result<Option<MenuConfigRow>, _>;
    async fn insert_draft(&self, n: &NewMenuConfig) -> Result<(), _>; // status='draft', is_active=false, now/now
    async fn update_draft(&self, id: &str, name, description, routes_json, new_etag,
                          expected_etag: &str) -> Result<bool, _>;    // ... WHERE id AND deleted_at IS NULL AND routes_etag = ?
    async fn publish(&self, id: &str) -> Result<(), _>;               // 三方言事务逐字（白名单：两语句原子）
    async fn soft_delete(&self, id: &str) -> Result<bool, _>;         // SET deleted_at/updated_at = now
    async fn active_routes(&self) -> Result<Option<String>, _>;       // is_active=TRUE LIMIT 1 BY version DESC
    async fn max_version(&self) -> Result<i64, _>;                    // COALESCE(MAX(version),0)（含软删）
}
```

- `MenuConfigStoreError{Database, Backend}`；方言表达式 helper（`routes_json_text_expr` / `now_expr` / `json_param_cast` / `select_fields`）随 SQL 逐字迁入。
- **publish 的事务保留在 SQL 实现内部**（三方言 `begin/commit` 分支逐字——白名单语义，不是新加事务）。

## 2. Service 业务逻辑保留（`menu_config_svc.rs`）

`validate_routes_json` / `nanoid` / `etag::compute` / draft-only + if_match 校验 / patch 合并 / clone 命名 / delete 的 published 守卫 / `sanitize::strip_internal_fields` / `to_detail`/`to_summary` 全部留 svc；`next_version` = `store.max_version()+1`。方法签名与路由零改动。

## 3. InMemory（`Mutex<Vec<Row>>`，无 Clock——三方言三时钟语义 C 级不注入，行内记 `Utc::now()`）

- list/get：`deleted_at.is_none()` 过滤 + version DESC。
- insert_draft：version 冲突 → `Backend`（镜像 UNIQUE(version)）。
- update_draft：`id 匹配 && 未软删 && routes_etag == expected` → 替换字段 → true（镜像乐观锁 WHERE）。
- publish：**单锁内两步**（全量 is_active=false → 目标行 status/published_at/is_active/updated_at）——原子性镜像。
- soft_delete：`deleted_at = Some(now)`（幂等 WHERE deleted_at IS NULL）；version 不回退（max_version 遍历含软删行）。
- active_routes：is_active && 未软删 → version DESC 取首个 routes_json。

## 4. 测试

- **contract 两臂**（InMemory + MySQL 1 库 1 迁移）：CRUD/ETag 乐观锁冲突/软删后 version 不回退/publish 激活切换/clone 语义；sqlite 真值由既有 `menu_config_service_test` 在 `sqlite::memory:` 保持（零改动）。
- **inmemory**（零 DB）：insert version 冲突、stale etag→false、publish 原子切换（发布后旧激活行熄灭）、软删后 get 不可见/max_version 不回退、active_routes 与 sanitize 前的原始值。
- **保留**：`menu_config_service_test`（sqlite 真库 6 例）、`pg_roundtrip_test`（PG 方言保真）。

## 5. 门禁

同前 + `cargo check -p prue_backend --features postgres --tests`（三方言 PG 臂编译）。
