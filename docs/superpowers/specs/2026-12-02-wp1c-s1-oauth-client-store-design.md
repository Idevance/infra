# WP-1C-S1 OAuthClientStore 纵切设计

**日期：** 2026-12-02
**分支：** `feat/wp1c-s1-oauth-client-store`（自 github/main `bd5722f8`）
**输入：** `docs/testing/wp1c-survey/`（01 盘点 / 03 方言 / 04 白名单 / 05 模板 / 07 路线图）+ WP-1C-03 Stage-A 评估
**范围：** token-service `token_oauth_clients` 单表 CRUD 抽取为 `OAuthClientStore` trait + SQL/InMemory 双实现；测试提速（11 个 DB 用例迁 L2）

## 1. 现状

`src/service/oauth_client_svc.rs` 直接持有 SQL：`find_by_id` / `insert` / `seed_default_clients` / `list`（QueryBuilder LIKE+分页）/ `update`（patch 合并+显式 updated_at）/ `delete` / `reset_secret`。无事务、无行锁（不在 04 §5 白名单）。调用方：`routes/admin.rs`、`routes/api_key.rs`、`routes/access.rs:102`、`routes/refresh.rs:140`、`main.rs:70`（seed）。

测试：`tests/oauth_client_test.rs` 13 例（11 DB 驱动逐例建库 + 2 纯函数）。基线 pass2 9,997ms（WP-0 8,850ms）。

## 2. Store 设计

### 2.1 trait（`src/store/mod.rs` 扩展）

```rust
#[async_trait]
pub trait OAuthClientStore: Send + Sync {
    async fn find(&self, client_id: &str) -> Result<Option<Client>, OAuthClientStoreError>;
    async fn insert(&self, client: &Client) -> Result<(), OAuthClientStoreError>;
    async fn count(&self) -> Result<i64, OAuthClientStoreError>;
    async fn list(&self, keyword: Option<&str>, status: Option<&str>, page: u32, size: u32)
        -> Result<(Vec<ClientView>, i64), OAuthClientStoreError>;
    async fn update_fields(&self, client_id: &str, name: String, permissions: Vec<String>,
        grant_types: Vec<String>, access_token_ttl_sec: i64, refresh_token_ttl_sec: i64,
        status: String) -> Result<bool, OAuthClientStoreError>;
    async fn update_secret_hash(&self, client_id: &str, secret_hash: &str)
        -> Result<bool, OAuthClientStoreError>;
    async fn delete(&self, client_id: &str) -> Result<bool, OAuthClientStoreError>;
}
```

- `OAuthClientStoreError { Database(#[from] sqlx::Error), Backend(String) }` + `into_sqlx_error()`（token 既有范式，05 §3）。
- `ClientPatch` / `ClientView`（含 `From<ClientRow>`）移入 `store/mod.rs`；`oauth_client_svc` `pub use` re-export 保路由兼容（`admin.rs` / `api_key.rs` 引用不变）。
- **SQL 逐字迁移**（`CLIENT_COLUMNS`、INSERT/UPDATE/DELETE/QueryBuilder list 全部原样），不改写、不加事务。

### 2.2 SQL 实现（`src/store/oauth_client.rs`，与既有 `mysql.rs` TokenStore 共存）

`SqlOAuthClientStore { pool: DbPool }`。`updated_at` 由 SQL 实现内部 `Utc::now()` 显式写（保持现行为，见迁移 V001 的 `ON UPDATE CURRENT_TIMESTAMP` 注释）。list 的 `page.max(1)` / `size.clamp(1,200)` clamp 逻辑保留在实现内部（InMemory 镜像）。

### 2.3 Service 双入口（`oauth_client_svc.rs`）

- `*_with_store<S: OAuthClientStore + ?Sized>` 泛型入口承载业务逻辑：
  - `seed_default_clients_with_store`：`count()`→>0 返回 0，否则循环 `insert` 4 个默认客户端（`default_clients()`/hash 留 svc；不加事务——保持现行为）。
  - `update_with_store`：`find`→patch 应用（留 service）→`update_fields`。
  - `reset_secret_with_store`：`generate_client_secret()`→`hash_client_secret`→`update_secret_hash`。
  - find/insert/list/delete 无业务逻辑，legacy 入口直接委托 store。
- legacy `&DbPool` 签名原样保留：`SqlOAuthClientStore::new(pool.clone())` 委托 + `map_err(into_sqlx_error)`。**原测试零改动跑 100% 绿**。
- `generate_client_secret` / `generate_client_id` 纯函数留 svc。

### 2.4 InMemory（`src/store/in_memory.rs` 扩展）

- `InMemoryOAuthClientStore`：`Mutex<HashMap<String, Row>>`（`Row = Client + created_at/updated_at`），无 Clock（`insert` 记 `Utc::now()`，同刻并列不断言顺序）。
- insert 重复 PK → `Err(Backend("duplicate ..."))`（镜像裸 INSERT 主键冲突语义；并发同 id 恰一个赢家）。
- list：keyword→`%kw%` 经 file 的 LIKE DP 匹配器（复制 `sql_like_contains`/`like_match`，匹配 client_id OR name）；status 精确相等；clamp 同 SQL；`created_at DESC`。
- update_fields/update_secret_hash：行存在→替换字段+`updated_at=now`→true；不存在→false。
- `set_forced_error(Option<String>)`。

## 3. 方言非等价项（排除出 contract，文档化）

| 项 | 语义 | 处置 |
|---|---|---|
| MySQL `*_ai_ci` LIKE/比较大小写不敏感 | keyword 大写在 MySQL 命中、PG/InMemory 不命中 | contract 排除大写 keyword；inmemory 测试不覆盖 |
| LIKE `\` 默认转义符 | 含 `\` 的 keyword 行为双方言一致但 InMemory 当字面量 | 复制 file 头注释缺口声明，不测 |
| keyword `%`/`_` 通配注入（无 ESCAPE，`format!` 直接拼 pattern） | 双方言与 DP 一致按通配符处理 | contract 可覆盖（一致项） |
| `affected` 语义 | MySQL 值未变（含同秒 updated_at 未变）affected=0→update 返回 false；PG/InMemory 行存在即 true | 生产行为不修正；contract 排除「同值重复 update」场景；交付报告记录 |
| ON UPDATE CURRENT_TIMESTAMP（MySQL V001 列级） | 漏写 updated_at 的 UPDATE 双方言语义分歧 | 已被现实现显式写 updated_at 缓解；PG 静态断言已有 |
| JSON vs JSONB 绑定 | sqlx Json 双方言绑定一致 | `pg_roundtrip_test` oauth 用例不动（保真） |

## 4. 测试计划

- **contract**（`tests/oauth_client_store_contract_test.rs`，test-kit）：两臂 `InMemoryOAuthClientStore` + `SqlOAuthClientStore`（1 库 1 迁移、`contract-oc-` 唯一 key 隔离）；断言 find/insert 往返（JSON 字段）、count、list keyword/status/分页、update_fields、update_secret_hash、delete 幂等、并发同 id 单赢家。
- **inmemory**（`tests/oauth_client_store_inmemory_test.rs`，test-kit）：承载旧 11 个 DB 用例的等价断言（经 service `*_with_store` 入口覆盖 patch 合并/seed 幂等/reset 40 字符 secret 业务逻辑）+ forced-error + 并发同 id。零 DB / 零 sleep / 每用例隔离实例。
- **旧 `oauth_client_test.rs`**：删 11 个 DB 用例（映射表见交付报告），保留 2 个纯函数测试。
- **不动**：`pg_roundtrip_test.rs` oauth 用例（JSONB/ON UPDATE 方言保真）；`api_key_auth_test` / `access` / `refresh` 相关 HTTP+鉴权+DB 组合用例（不等价，保留）。

## 5. 预期收益（实施后同口径复测验证，不预估承诺）

oauth_client_test 11 例 DB→0 建库；新增 contract target 1 库 1 迁移 + inmemory target 0 库。复测口径：默认臂逐 target pass2 一遍（新 target 同遍）。

## 7. HTTP 层切内存 store（用户裁决 2026-12-02）

用户裁决：HTTP 测试不必模拟到真落库——HTTP → handler → service 走注入的内存 store；store 单独由 contract 测试（InMemory ≡ SQL）验证。首版把 store 做成 service 内联 `SqlXxx::new(pool)`，HTTP 层拿不到内存 store，故本轮补注入点。

### 7.1 生产侧
- `TokenServerState` 新增 `token_store: Arc<dyn TokenStore>`、`oauth_client_store: Arc<dyn OAuthClientStore>`；生产装配（`main.rs`）填 SQL 实现。
- 14 处 handler 调用由 `xxx_svc::f(&state.db, ..)` 改为 `xxx_svc::f_with_store(state.<store>.as_ref(), ..)`；各调用点的错误映射不变（原本就都是固定 HTTP 响应，不依赖 `sqlx::Error` 内容）。
- `oauth_client_svc::insert_with_store` 薄转发（与其余入口对称）。

### 7.2 内存实现进默认编译（修改任务书 §3 / 05 模板的一条约定）
CI 不带 `--features test-kit`，contract/inmemory 此前在 CI 上从未运行；HTTP 测试注入内存 store 也要求默认 build 可用。`store::in_memory` 去掉 cfg，4 个 test target 去掉 `required-features`。回退方式同 S2。

### 7.3 测试改造（15 例：14 例零 DB + 1 例真库冒烟）
| target | 改造 |
|---|---|
| `api_key_test`(3) / `api_key_auth_test`(5) | `common::build_state(spawn_mysql())` → `build_state_inmemory()` |
| `client_credentials_test`(7) | `build_state()` 走内存；`seed_client` 经 `state.oauth_client_store`；auth code 经 `save_with_store`；**`client_credentials_issues_token_for_bound_user` 保留真库**（经默认 SQL 装配走 `/tokens/access`） |

### 7.4 验收标准
全绿 + 突变验证（分别弄坏 service / handler / 内存 store，对应 HTTP 测试必须变红）。
