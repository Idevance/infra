# WP-1C-S2 file-service 写路径 Store 收口设计

**日期：** 2026-12-02
**分支：** `feat/wp1c-s2-file-write-store`（自 github/main `bd5722f8`）
**输入：** survey 02 §3.6（Presign 并入 FileStore）、04 §1.5（file 无事务）、05 模板、07 S2 行
**范围：** `FileMetadataStore` 扩写方法（`file_presign_urls` 并入）+ service 写路径编排抽 `*_with_store` 泛型入口；旧 HTTP 组合测试收口裁决

## 1. 现状

`src/services/file.rs` 写路径直接持有 SQL：`save_file_info`（INSERT file_files 12 列）、`delete_file_info`（QueryBuilder where_id+and_tenant）、`save_presign_url`（INSERT file_presign_urls 7 列）、`delete` 流程（先删 presign → 删对象 → 删 metadata）、`cleanup_expired`（删过期 presign → 查过期临时文件 → 逐个 presign/对象/metadata 删除）。src 无事务（补偿式上传，04 §1.5）——**保持，不加事务**。

## 2. Store 设计

### 2.1 trait 扩写（`store/mod.rs`，7 个新方法）

```rust
async fn save_file_info(&self, info: &FileInfo) -> Result<(), _>;
async fn delete_file_info(&self, id: &str, scope: &TenantScope) -> Result<bool, _>;   // and_tenant（用户路径）
async fn delete_file_metadata_by_id(&self, id: &str) -> Result<bool, _>;              // 裸 id（cleanup 系统维护跨租户路径，语义差异注释标明）
async fn save_presign_url(&self, presign: &PresignUrl) -> Result<(), _>;
async fn delete_presign_urls_for_file(&self, file_id: &str) -> Result<u64, _>;
async fn delete_expired_presign_urls(&self, now: DateTime<Utc>) -> Result<u64, _>;
async fn find_expired_temporary_files(&self, now: DateTime<Utc>, limit: i64) -> Result<Vec<FileInfo>, _>;
```

SQL **逐字**迁入 `store/sql.rs`（INSERT 列清单/QueryBuilder 片段/is_temporary bind/OFFSET 保护/order 全部原样）。

### 2.2 Service 编排抽泛型入口（`services/file.rs`）

- `upload_with_store(store, storage, data, meta, scope, max_file_size)` — 大小限制/scope 裁决/TTL/hash/对象写/元数据写/补偿删对象全部承载。
- `delete_file_with_store(store, storage, id, scope)` — get → 删 presign → 删对象 → 删 metadata（幂等重试语义保持）。
- `create_presign_url_with_store(store, storage, req, scope)` — TTL 校验/钳制/presign 生成/落库。
- `cleanup_expired_with_store(store, storage, limit)` — 过期 presign 清理 → 过期临时文件枚举 → 逐个删除（对象删除失败保留 metadata 重试语义保持）。
- `FileService` 方法薄委托（`self.metadata_store.as_ref()` + `self.storage.as_ref()`）；`pool_ref()` 保留（migration_state 路由用）。

### 2.3 InMemory（`store/in_memory.rs` 扩展）

- 新增 `presigns: Arc<RwLock<Vec<PresignUrl>>>`；`save_file_info` 沿用 WP-1C-02 已确立的「存在即替换」语义（与 SQL 裸 INSERT 重复 PK 报错的分歧记录于报告；上传 id 为 UUID 实际不可撞）。
- cleanup 按 `expires_at` 过滤；`find_expired_temporary_files` 镜像谓词 `is_temporary && expires_at <= now` + `ORDER BY expires_at ASC` + `limit.max(1)`；固定时间数据无 Clock。

## 3. 测试计划

- **contract 扩写**（两臂，1 库 1 迁移）：写路径往返（save→get 全列含 hash/is_temporary/expires_at）、delete 终态与 scope 隔离、presign 生命周期（save→按 file 清理→按过期清理）、cleanup 过期枚举谓词与 limit。
- **inmemory 新测试**：upload_with_store 的 SHA-256 持久化/empty hash/同内容同 hash/oversize 拒绝无记录（经业务入口，LocalStorage + InMemory store，零 DB 零 HTTP）；delete 幂等；cleanup 过期过滤；presign 生命周期。
- **收口裁决**（如实映射表）：`upload_hash_test`(5)/`tenant_isolation_test`(5)/`query_files_test`(7) 是 HTTP+JWT+LocalStorage+DB 组合——store 层不等价（multipart 解析/JWT 鉴权/路由层行为），**全部保留**；store 可等价覆盖的断言（hash 列持久化等）以 inmemory 新测试承载但不删旧用例。

## 4. 门禁与复测

同 S1 流程：fmt/clippy/check postgres/5 CI 脚本/openapi 无漂移；默认臂逐 target pass2 复测对比。

## 6. HTTP 层切内存 store（用户裁决 2026-12-02，替代 §3 的"全部保留"）

原 §3 以"HTTP+JWT+LocalStorage+DB 组合不等价"为由保留全部组合用例，实测净收益 ≈ 0。用户裁决改为分层：
**HTTP 测试不必模拟到真落库——HTTP → handler → service 走注入的内存 store；store 单独由 contract 测试（InMemory ≡ SQL）验证。**

### 6.1 生产侧
- `FileService::with_store(pool, metadata_store, …)`：注入装配入口；`new` 委托之，生产装配路径不变。
- `routes::create_state_with_store(…)`：与 `create_state` 并列；`create_state` 仍是唯一的生产装配点。
- `FileService.pool` 仅剩 `pool_ref()`（migration_state 路由）使用；零 DB 测试传入惰性"绊线池"。

### 6.2 内存实现进默认编译（修改任务书 §3 / 05 模板的一条约定）
- `store::in_memory` 去掉 `#[cfg(any(test, feature = "test-kit"))]`，三个 test target 去掉 `required-features`。
- 原因：CI 不带 `--features test-kit`（workflows 中无任何引用），上一轮新增的 contract/inmemory 在 CI 上一次都没跑过；HTTP 测试要注入内存 store，就必须在默认 build 可用。
- 影响面：无生产代码路径引用；回退方式为恢复 1 行 cfg 并给 CI 全线加 feature。

### 6.3 测试改造（22 例：21 例零 DB + 1 例真库冒烟）
| target | 改造 |
|---|---|
| `query_files_test`(12) | 全切内存；裸 SQL seed → `store.insert`；`service_query` 复用 router 同一 state |
| `tenant_isolation_test`(5) | 全切内存；`seed_file` 经 store；行存在性经 `get_file_info(CrossTenant)` 断言 |
| `upload_hash_test`(5) | 4 例切内存；**`upload_persists_sha256_of_known_content` 保留真库**——覆盖"默认装配（`create_state` 装 SQL store）+ 真列写入"，这是注入绕过的唯一缝隙 |

SQL 特有语义不下沉丢失：巨大 OFFSET、LIKE、租户谓词进 SQL 由 contract MySQL 臂断言（既有步骤 1-5 + 写路径 1-8）。

### 6.4 验收标准
除全绿外必须有**突变验证**：分别弄坏生产行为与内存 store，确认对应 HTTP 测试变红（证明测试仍经由注入路径且断言有效）。
