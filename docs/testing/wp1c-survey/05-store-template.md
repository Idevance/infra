# P0-5 Store 抽象现状核对 → 标准模板清单

**状态：SURVEY DRAFT（P0 只读调查产物）**
**核对基线：** research/wp1c-03-stage-a-oauth-client-assessment HEAD（= github/main `bd5722f8` + 3 个 docs 提交）
**核对对象：** WP-1C-01 TokenStore（`services/token-service/src/store/`）+ WP-1C-02 FileMetadataStore（`services/file-service/src/store/`）
**调查日期：** 2026-12-02

## 1. 结论

两范式骨架（feature gate、错误枚举、Service 双入口、contract/inmemory 双测试文件、`[[test]]` required-features）**完全一致**；不一致均为表层的、有正当理由的域适配。任务书描述的 Contract「1 InMemory + 1 MySQL + 1 PG 臂」需要修正为：**Contract 实际是 2 臂（1 InMemory + 1 MySQL），PG 走独立专用 PG 测试文件**（`#![cfg(feature = "postgres")]` + `TEST_PG_URL` env 双层启用）。

后续切片模板选择：**查询类切片以 file-service（WP-1C-02）为模板**（含 LIKE DP 匹配器、方言缺口显式文档化、contract 数据集复用）；**TTL/标记类切片以 token-service（WP-1C-01）为模板**（含 Clock 注入全套）。

## 2. 模块布局

| 文件 | 职责 | 证据 |
|---|---|---|
| `src/store/mod.rs` | trait + 错误枚举 +（可选）Clock + DTO + 模块声明/再导出 | token `store/mod.rs:1-12`；file `store/mod.rs:1-12` |
| `src/store/mysql.rs`（token）/ `sql.rs`（file） | 生产 SQL 实现，持有 `DbPool`，双方言 | token `store/mysql.rs:11-24`；file `store/sql.rs:49-62` |
| `src/store/in_memory.rs` | 仅测试/test-kit 编译的内存实现 | 见 §4 |

模块声明 + feature gate 写法（两范式逐字一致）：

```rust
pub mod sql;          // 或 pub mod mysql;  — 生产实现无条件编译

#[cfg(any(test, feature = "test-kit"))]
pub mod in_memory;    // InMemory 仅 test / test-kit 编译
```

lib.rs 挂载为普通 `pub mod store;`（token `lib.rs:177`；file `lib.rs:9`）。集成测试经 `<svc>::store::in_memory::InMemoryXxxStore` 导入（token `tests/token_store_inmemory_test.rs:9`；file `tests/file_metadata_store_inmemory_test.rs:9`）。

## 3. trait 形态

- `#[async_trait] pub trait XxxStore: Send + Sync`，方法全部 `async fn` + `&self`，返回 `Result<T, XxxStoreError>`（token `mod.rs:49-74`；file `mod.rs:69-86`）。
- 参数风格按域选择：token 用标量参数（`mod.rs:52-73`）；file 用 DTO + 每方法强制租户作用域 `&FileMetadataQuery, &TenantScope`（`mod.rs:73-77`），注释明确「scope 在每个方法上强制，测试替身无法绕过租户隔离」（`mod.rs:64-67`）。
- 错误枚举（两范式同构）：

```rust
#[derive(Debug, Error)]
pub enum XxxStoreError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("store backend error: {0}")]
    Backend(String),
}
```

  证据：token `mod.rs:28-34`；file `mod.rs:44-51`。
- 错误出口两种（按 service 层既有签名选择，不得新造第三种）：
  - `into_sqlx_error()`：`Database(e)` 原样归还 `sqlx::Error`，`Backend(msg)` 映射 `sqlx::Error::Protocol(msg)`（token `mod.rs:36-45`），用于 legacy `&DbPool` 入口保持 `Result<_, sqlx::Error>` 签名（`service/revoke_svc.rs:25-30`）。
  - `From<StoreError> for AppError`：file 用法，`Backend` 映射为脱敏的 `AppError::internal("DB_ERR", ...)`，不泄露注入的错误消息（`store/mod.rs:53-62`；测试验证 `file_metadata_store_inmemory_test.rs:396-416`）。
- Service 双入口范式：
  - 核心：`pub async fn xxx_with_store<S: XxxStore + ?Sized>(store: &S, ...) -> Result<_, XxxStoreError>`（token `revoke_svc.rs:5-11`；file `services/file.rs:94-107`）。
  - 兼容：`pub async fn xxx(pool: &DbPool, ...)` 内部 `SqlXxxStore::new(pool.clone())` 委托 + `map_err`（token `revoke_svc.rs:25-30`；file `file.rs:338-349` 委托 `self.metadata_store.as_ref()`）。

## 4. InMemory 实现约定

- **锁与容器**：写路径需原子检查-写入（一次性消费）用单把 `Arc<Mutex<InnerState>>` + HashMap（token `in_memory.rs:60-79`）；读多写少查询域用 `Arc<RwLock<Vec<Row>>>`（file `in_memory.rs:72-76`）。
- **Clock 注入**：`pub trait Clock: Send + Sync { fn now(&self) -> DateTime<Utc>; }` + `SystemClock`（token `store/mod.rs:13-25`）；`ManualClock`（`Arc<Mutex<DateTime<Utc>>>`，`advance/advance_secs/set`，Default 固定纪元 2026-01-01T00:00:00Z）（`in_memory.rs:9-51`）；工厂 `with_manual_clock() -> (Self, Arc<ManualClock>)`（`in_memory.rs:90-94`）。**域含 TTL/过期语义才注入 Clock；纯查询域用固定时间戳数据即可**（file 无 Clock，测试用固定 `base_time()`）。
- **消灭 sleep**：过期全部 `clock.advance_secs(...)` 推进（`token_store_inmemory_test.rs:38,89-93,205-212` 1ms 边界精度），文件头声明 Zero sleep（`:1-6`）。实测 13 用例 0.14s / 0 建库 / 0 sleep（`wp1c-token-store/03-performance-and-delivery-report.md:12`）。
- **唯一约束模拟**：按 SQL 真实语义二选一——重复键幂等 `entry().or_insert()`（token `in_memory.rs:122-127`「Mirror SQL duplicate-PK idempotency」，重复 revoke 不覆盖原过期时间，测试 `:24-45`）；存在即替换（file `in_memory.rs:89-97`）。反向约束（必须报错不得静默覆盖）见 `wp1c-next-slice/02-recommended-architecture.md:139`。
- **LIKE 匹配器**：`sql_like_contains` 包装 `%filter%` 后走单行滚动 DP `like_match`，`%`/`_` 按 Unicode 标量匹配（file `in_memory.rs:29-66`）；头注释显式记录不模拟的方言缺口：反斜杠转义、大小写敏感性（`in_memory.rs:19-28`）。禁止 `str::contains` 充当（回归守卫 `file_metadata_store_inmemory_test.rs:425-447`）。
- **强制错误注入**：token `set_forced_error(Option<String>)`（`in_memory.rs:98-108`）；file `set_error(Option<impl Into<String>>)`（`in_memory.rs:106-112`）。语义：验证错误传播与映射，不代表真实 DB 错误变体（`wp1c-next-slice/02-recommended-architecture.md:175`）。
- **查询语义镜像**：file 复刻 `narrow_tenant_id` 与 scope AND fail-closed（`in_memory.rs:166-172`）、`created_at DESC` + id tiebreak（`190-194`）、offset 溢出保护（`196-202`）。

## 5. Contract 测试结构

- 文件命名：`tests/<域>_store_contract_test.rs`（双实现共享契约）+ `tests/<域>_store_inmemory_test.rs`（纯 L2）。
- 泛型断言签名两种形态：token `async fn assert_token_store_contract<S: TokenStore + Clone + Send + Sync + 'static>(store: S)`（并发断言才要求 `Clone`，`token_store_contract_test.rs:10,106-114`）；file `async fn assert_file_metadata_store_contract<S: FileMetadataStore + Sync>(store: &S)`（默认更轻，`file_metadata_store_contract_test.rs:85`；LIKE 专项第二套件 `:346`）。
- **入口组织（实测核对）**：`contract_inmemory_*` + `contract_mysql_*` 两臂（token `:117-128`；file `:261-295`）。**PG 不进 contract**，独立 PG 专用文件 + 文件级 `#![cfg(feature = "postgres")]` + `TEST_PG_URL` 未设时 `eprintln!("[skip]")` 放行不失败（token `tests/pg_roundtrip_test.rs:16,24-32`；file `tests/pg_roundtrip_test.rs:14-27`、`pg_correctness_test.rs:14-27`）。
- **1 库 1 迁移**：`common::spawn_mysql()` 共享模式建唯一 `test_<pkg>_<pid>_<uuid>` 库（token `common/mod.rs:61-85`；file `common/mod.rs:41-83`），迁移一次跑完——token 复用生产 `db::MIGRATIONS` 防清单漂移（`common/mod.rs:18-22,106-129`）；file 走 `db::ensure_schema`（`common/mod.rs:70-76`）。contract target 每方言只建 1 次库（`wp1c-token-store/03-performance-and-delivery-report.md:14`）。
- 双臂共享同一数据集函数：`contract_dataset()` 同时喂 InMemory（`with_files`）与 SQL（裸 INSERT bind 循环）（file `file_metadata_store_contract_test.rs:23-67,267-295`）；时间戳取整秒对齐 MySQL DATETIME 精度（`:15-21`）。
- 子场景隔离：token 用 `contract-jti-`/`contract-rt-`/`contract-ac-` 唯一 key 前缀（`token_store_contract_test.rs:17-101`）；file 用 tenant_id 1/2 分区（`file_metadata_store_contract_test.rs:45-65,333-335,361-364`）。

## 6. inmemory 测试文件与 feature 约束

- Cargo.toml `[[test]]` 段（逐字可复制）：

```toml
test-kit = []   # 不进 default；default = ["mysql"] 只含方言 feature

[[test]]
name = "token_store_inmemory_test"
path = "tests/token_store_inmemory_test.rs"
required-features = ["test-kit"]

[[test]]
name = "token_store_contract_test"
path = "tests/token_store_contract_test.rs"
required-features = ["test-kit"]   # contract 也挂：它 import 了 InMemory 实现
```

  证据：token `Cargo.toml:21,25-27,81-89`；file `Cargo.toml:10,14-16,61-69`。
- `test-kit` **不携带依赖**；测试所需 dev-deps 走 `[dev-dependencies]`（testcontainers、testcontainers-modules(mysql)、tempfile、tokio macros 等）。
- 禁 `#[cfg(test)]` 的原因：integration tests 是独立 crate，无法访问库 crate 的 `#[cfg(test)]` 模块（`wp1c-token-store/02-architecture-and-next-steps.md:29-30`）。`#[cfg(any(test, feature = "test-kit"))]` 保证 lib 单测也能用。
- 运行命令：`cargo test -p token_service --features test-kit --test token_store_inmemory_test`（`wp1c-token-store/03-performance-and-delivery-report.md:49`）。
- inmemory 文件头三行约定：零 DB / 零 sleep / 每用例隔离实例（`token_store_inmemory_test.rs:1-6`）。

## 7. 两范式不一致之处与标准裁决建议

| 差异点 | token（WP-1C-01） | file（WP-1C-02） | 标准建议 |
|---|---|---|---|
| SQL 实现文件名 | `mysql.rs`（实际双方言） | `sql.rs`（名称更准确） | **`sql.rs` 为标准**；新切片定名需统一裁决（next-slice §2 曾用 `mysql_oauth_client.rs`，`wp1c-next-slice/02:15-19`） |
| 错误出口 | `into_sqlx_error()` | `From → AppError` | 按 service 层既有签名选择；`into_sqlx_error` 为 next-slice 已定沿用形态（`02-recommended-architecture.md:170-176`） |
| Clock | 全套注入 | 无（固定时间戳数据） | 含 TTL/过期语义才注入 |
| 锁 | `Mutex`（写原子优先） | `RwLock`（读多写少） | 检查-写入用 `Mutex`；只读查询可 `RwLock` |
| forced-error API | `set_forced_error` | `set_error` | 统一为 `set_forced_error` |
| contract 里 `mod common` | 内部 `#![allow(dead_code)]`（`common/mod.rs:10`） | 引用侧 `#[allow(dead_code)] mod common;`（`file_metadata_store_contract_test.rs:4-5`） | token 的内部声明处更标准 |
| 泛型断言签名 | 按值 `S: Clone + 'static` | 按引用 `&S: Sync` | 默认 `&S`；需并发断言才 `Clone` |
| InMemory 构造 | `with_manual_clock()` 配对工厂 | `Default/new/with_files(iter)` | Clock 域保留工厂；播种需求加 `with_files` |

## 8. 新切片可直接复制的结构 checklist

**源码**
- [ ] `src/store/mod.rs`：模块声明 + trait + 错误枚举 + 出口映射（模板：token `mod.rs:1-74`；查询域：file `mod.rs:1-86`）
- [ ] `src/store/sql.rs`（建议名）：`#[derive(Clone)] pub struct SqlXxxStore { pool: DbPool }` + `new/pool` + `#[async_trait] impl`；共享 WHERE 用 `macro_rules!` 保证 COUNT==list 语义（file `sql.rs:22-45,49-102`）
- [ ] `src/store/in_memory.rs`：容器 + forced-error + 幂等/替换语义 +（如需）ManualClock +（如需）LIKE DP（token `in_memory.rs:1-189`；file `in_memory.rs:1-229`）
- [ ] `src/lib.rs` 加 `pub mod store;`
- [ ] `src/service/<域>_svc.rs`：`*_with_store<S: XxxStore + ?Sized>` + legacy `&DbPool` 委托（token `revoke_svc.rs:1-37`；file `file.rs:94-118`）

**构建**
- [ ] `[features] test-kit = []`（不进 default）；两个 `[[test]]` + `required-features`；dev-deps 就位

**测试**
- [ ] `tests/<域>_store_contract_test.rs`：泛型断言 + InMemory/MySQL 两臂 + 共享数据集函数
- [ ] `tests/<域>_store_inmemory_test.rs`：零 DB/零 sleep、Clock 推进边界、幂等键、并发唯一赢家、forced-error、实例隔离
- [ ] `tests/common/mod.rs`：`spawn_mysql()`（共享唯一库 + testcontainers 回退 + 一次迁移），保留内部 `#![allow(dead_code)]`
- [ ] （可选 PG 专项）`tests/<域>_pg_test.rs`：`#![cfg(feature = "postgres")]` + TEST_PG_URL 未设跳过 + `CREATE DATABASE` 唯一库

**门禁命令**（交付 Slice 时必过）：`cargo test -p <svc>`（默认臂）→ `--features test-kit --test <inmemory/contract>` → `cargo check --no-default-features --features postgres --tests` → `clippy --all-targets --features test-kit -- -D warnings` → fmt → 5 个 CI 门禁脚本（`wp1c-token-store/03-performance-and-delivery-report.md:48-53`）。

**红线**：不删不弱化原有 MySQL/PG 集成测试（`wp1c-token-store/02-architecture-and-next-steps.md:44`）；Store 不吞 `sqlx::Error` 变体、不加事务/锁/通用 builder（`wp1c-next-slice/02-recommended-architecture.md:79,118`）。
