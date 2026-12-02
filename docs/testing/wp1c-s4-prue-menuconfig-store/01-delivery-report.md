# WP-1C-S4 prue MenuConfigStore（三方言试点）交付报告

**日期：** 2026-12-02
**分支：** `feat/wp1c-s4-prue-menuconfig-store`（自 github/main `bd5722f8`）
**Spec：** `docs/superpowers/specs/2026-12-02-wp1c-s4-prue-menuconfig-store-design.md`
**范围：** `prue_menu_configs` SQL 层抽 `MenuConfigStore`（MySQL/PG/SQLite 三方言 + InMemory）；publish 事务白名单语义原样保留

## 1. 交付物

| 类别 | 文件 | 说明 |
|---|---|---|
| Store 契约 | `src/store/mod.rs`（新） | trait（list/get/insert_draft/update_draft/publish/soft_delete/active_routes/max_version）+ `MenuConfigRow`（FromRow）+ `NewMenuConfig` + `MenuConfigStoreError` + `From→AppError` |
| SQL 实现 | `src/store/sql.rs`（新） | `SqlMenuConfigStore`；三方言 json 表达式/时钟表达式/强转后缀 helper **逐字迁入**；publish 三方言 `begin/commit` 事务分支**逐字保留**（survey 04 §1.4 白名单：两语句原子） |
| InMemory | `src/store/in_memory.rs`（新） | `Mutex<Vec<MemRow>>`；软删版本不回退（max_version 含软删）、UNIQUE(version) 冲突→Err、update_draft 乐观锁 WHERE 镜像、publish 单锁两步原子镜像、`set_forced_error` |
| Service | `src/service/menu_config_svc.rs` | 校验/nanoid/etag/draft+if_match 守卫/patch 合并/clone 命名/published 删守卫/sanitize/DTO 转换全部保留；SQL 全部委托 store；路由签名零改动 |
| Contract 测试 | `tests/menu_config_store_contract_test.rs`（test-kit） | 两臂 8 步契约：CRUD 往返/dup version/乐观锁/软删版本/publish 激活切换/active_routes |
| InMemory 测试 | `tests/menu_config_store_inmemory_test.rs`（test-kit） | 5 例零 DB |
| Fixture | `tests/common/mod.rs`（新） | 共享 MySQL 唯一库 + prue `ensure_schema` |
| Cargo.toml | test-kit + async-trait + uuid/testcontainers dev-deps + 2 `[[test]]` | 模板范式 |

## 2. 用例映射表

| 旧用例 | 裁决 | 说明 |
|---|---|---|
| `menu_config_service_test`（6 例，sqlite::memory:） | **保留原样零改动** | sqlite 真值由既有测试保持（任务书约定）；service 层业务逻辑（etag/软删版本/sanitize）继续覆盖 |
| `menu_config_model_test`（5 例） | 保留 | 纯模型 |
| `pg_roundtrip_test`（PG 臂） | 保留 | PG 方言保真（`routes_json::text`/`now()`/布尔语义） |
| 新增 | contract 2 例 + inmemory 5 例 | 本切片 |

## 3. 方言非等价项（contract 排除 + 文档化）

| 项 | 处置 |
|---|---|
| **MySQL JSON 列规范化**（存储时重排 JSON 文本：`{"v":"x"}` → `{"v": "x"}`） | contract 的 `routes_json` 断言改**语义比较**（parse 后相等）；SQLite TEXT 原样、InMemory 原样——测试头注释文档化 |
| 三方言三个时钟语义（MySQL NOW() 本地时区 / PG now() UTC / SQLite CURRENT_TIMESTAMP，C 级） | InMemory 不模拟（行内记 `Utc::now()`）；published_at/updated_at 的时区语义不进 contract |
| publish 事务原子性（两语句，白名单） | SQL 实现内事务逐字保留；InMemory 单锁镜像；并发发布竞争只能真库（既有 pg_roundtrip:149 覆盖） |

## 4. 复测（同口径 pass2，测试体 harness 时间；环境已清理干净后实测）

| target | 建库（MySQL）/遍 | 切片后 pass2 |
|---|---:|---:|
| `menu_config_store_inmemory_test`（新增，5 例） | **0** | 0.00s |
| `menu_config_store_contract_test`（新增，2 例） | **1**（1 库 1 迁移，prue 仅 V001 18 行） | 0.69s |
| `menu_config_service_test`（既有，sqlite::memory:） | 0（零改动） | 0.02s |
| `menu_config_model_test` | 0 | 0.00s |

如实说明：prue 原本就跑 `sqlite::memory:`（默认臂 MySQL 建库为 0），本切片不产生测试提速收益——其价值是 survey 07 定位的**三方言 Store 模板试点**（json 表达式/三方言事务/软删版本语义的 InMemory 等价复刻范式），并新增零 DB 承载层。MySQL 建库 +1 次/遍（contract 臂）。

## 5. 门禁（全过）

fmt / clippy `-D warnings`（test-kit）/ 默认臂全量绿 / `check --features postgres --tests` / service-standard / spec / contracts / db-naming / openapi 无漂移。

## 6. 遗留风险

1. InMemory `insert_draft` 对 dup version 返回 `Backend` 错误；SQL 臂是真实 UNIQUE 约束错误（23000/23505 变体）——变体不逐字对齐（store 错误枚举设计使然），contract 只断言 Err。
2. publish 的并发竞争窗口（两 UPDATE 事务）只能真库验证（既有 PG roundtrip 覆盖），InMemory 单锁是原子性镜像而非锁语义镜像。

## 7. 补充（同日）：内存实现进默认编译

CI 不带 `--features test-kit`（workflows 中无任何引用），本切片新增的 contract / inmemory 测试此前在 CI 上**一次都没跑过**。`store::in_memory` 去掉 `cfg(any(test, feature = "test-kit"))`，两个 test target 去掉 `required-features`；默认臂 19 → 26 例。无生产代码路径引用。回退 = 恢复 1 行 cfg + CI 全线加 feature。与 S1/S2 同一处理。
