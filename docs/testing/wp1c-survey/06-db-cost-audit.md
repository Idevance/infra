# P0-6 建库成本审计

**状态：SURVEY DRAFT（P0 只读调查产物）**
**调查日期：** 2026-12-02；实测证据当日采集，历史基线引自 WP-0 R1 artifact（`984be8f5`）
**共享环境：** MySQL `127.0.0.1:33306`（host TCP root 空密码）/ Redis `36379` / PG `5434`（postgres:coder@…/coder）；testcontainers 本机不可用

## 1. 结论（先行）

1. 当前 DB 测试是**逐用例建库 + 全量迁移、永不清理**模式。一次 MySQL 默认臂全量跑约建 **~290 个库**、PG 臂约 **~61 个库**（静态逐用例计数，见 §3）。
2. 该模式已在共享实例上积累 **MySQL 1409 个 `test_%` 残留库、PG 155 个残留库**（2026-12-02 实测清点，§2）——没有任何测试路径执行 `DROP DATABASE`。
3. 目标态（每 Store Contract 每方言 1 库 + InMemory 零库）可把一次全量 DB 建库/迁移从 ~350 次降到 **约 30 次量级**，且 L2 用例（InMemory）完全零 DB。量化对比见 §5。
4. 建库+迁移的直接墙钟成本与迁移 SQL 体量成正比（token 迁移含 rust_step + bootstrap 逻辑，单次 spawn_mysql 全迁移是 token 各 DB target pass1 数秒级的主要构成之一）。

## 2. 共享实例残留实测（2026-12-02）

| 实例 | 清点命令 | 残留 `test_%` 库 |
|---|---|---:|
| MySQL 33306 | `information_schema.SCHEMATA WHERE SCHEMA_NAME LIKE 'test\_%'` | **1409** |
| PG 5434 | `pg_database WHERE datname LIKE 'test_%'` | **155** |
| MySQL 业务库 | 同查询排除 `test_%` 与系统库 | 仅 `superpowers` 1 个 |

证据：`docker exec infra-mysql-mysql-1 mysql`（容器内 root 凭据访问）与 `docker exec infra-postgres-postgres-1 psql`，2026-12-02 执行。

成因（代码证据）：测试 fixture 只建不删——
- token `tests/common/mod.rs:61-85`：`spawn_shared` 只 `CREATE DATABASE`，无 DROP；
- file `tests/common/mod.rs:41-83`、各服务 `pg_*_test.rs` 的 `fresh_pg_pool`（如 token `tests/pg_roundtrip_test.rs:43-57`）同样只建不删。

风险：①共享实例 catalog 膨胀（1409+ 库已影响 information_schema 查询与运维体验）；②若复用库名策略替代唯一名会引入并行污染——本仓唯一名策略是对的，问题只在无清理。**收口建议（进入 P1 后实施）：测试进程退出时对自建库执行 DROP（best-effort），或按 CI 作业周期批量清理 `test_%` 老库；禁止 TRUNCATE 共享业务库。**

## 3. 每次全量跑的建库/迁移次数（静态逐用例计数）

口径：`#[test]`/`#[tokio::test]` 体中调用建库 helper 的次数（helper 名：`spawn_mysql` / `spawn_mysql_unmigrated` / `setup_db` / `spawn_db_env` / `fresh_pg_pool` / `fresh_pg_db` / `spawn_pg` / `spawn_db`）。逐文件矩阵见 `artifacts-ref/`（本调查 `/tmp/p0-dbspawn-matrix.txt`，整理后入库）。

### MySQL 默认臂（每次全量跑）

| 服务 | 有 DB 交互的测试文件 | 用例数 | 建库调用点 | 备注 |
|---|---:|---:|---:|---|
| token-service | 27 | 225 | 197 | 多数文件每用例 1 次（如 `service_jwt_grant_test` 21/21、`bootstrap_token_web_test` 14/14）；少数共享（`query_files` 类 12 用例 1 次调用是 file-service） |
| notification-service | 7 | 58 | 52 | membership_projection、announcement、rest_handler 等 |
| iam-service | 13 | 77 | 27 | 多文件共享少量 fixture（bootstrap_test 11 用例 3 次） |
| file-service | 6 | 32 | 16 | WP-1C-02 后 contract 已收敛（4 用例 2 次） |
| prue_backend | 1 | 4 | 3 | menu_config_service（MySQL+SQLite 双迁移） |
| audit-service | 1 | 3 | 4 | pg_roundtrip（PG 臂为主） |
| **合计** | **55** | **399** | **299** | |

> 说明：调用点数是静态源码计数；实际一次跑的建库次数 = 执行路径上的调用次数，量级与上表一致（~290–300）。PG 臂文件（`pg_roundtrip_test` 等）在默认臂编译下用例为空，不建库（WP-0 CSV 佐证：`bootstrap_token_admin_pg_test` 默认臂 passed=0）。

### PG 臂（`--features postgres` + `TEST_PG_URL`，每次全量跑）

| 服务 | PG 专用文件 | PG 用例（file-level cfg 计数） | 建库调用 |
|---|---:|---:|---:|
| token-service | pg_roundtrip(9) / pg_grant_unique(12) / bootstrap_token_admin_pg(5) / bootstrap_v008_concurrency_pg(9) | 35 | ~26 |
| iam-service | pg_roundtrip(6) / bootstrap_pg(7) | 13 | ~10 |
| notification-service | pg_roundtrip(9) | 9 | ~9 |
| file-service | pg_roundtrip(3) / pg_correctness(3) | 6 | ~11 |
| prue_backend | pg_roundtrip(4) | 4 | ~3 |
| audit-service | pg_roundtrip(3) | 3 | ~4 |
| **合计** | **13 文件** | **~70** | **~61** |

### 建库成本的构成

每次 spawn 不只是 `CREATE DATABASE`：①CREATE DATABASE（MySQL ~百 ms 级 / PG ~百 ms 级）；②连接池建立；③**全量迁移重放**——token `common/mod.rs:106-129` 逐文件逐语句执行（含 rust_step，如 V007/V008 bootstrap 逻辑），逐条 autocommit。各服务单次全迁移的体量（2026-12-02 静态统计）：

| 服务 | MySQL 迁移文件 | 非注释行数 | 备注 |
|---|---:|---:|---|
| iam-service | 12 | 302 | 含 V007/V008 bootstrap 重逻辑，最重 |
| token-service | 8 | 109 | 含 rust_step（bootstrap digest/V008 摘要迁移） |
| notification-service | 4 | 82 | |
| audit-service | 1 | 58 | |
| file-service | 3 | 36 | |
| prue_backend | 1(+sqlite 1) | 18 | 双迁移双方言 |

单次 spawn_mysql 全迁移在数秒量级（WP-0 逐 target 实测中 DB 初始化占其显著比例，target 级证据见 WP-0 `execution-baseline-*.md`）。因此「建库次数 × 全迁移重放」是 L3/L4 target 的公共固定成本。

## 4. 与 WP-0 基线的墙钟对照（供 §5 换算）

WP-0 R1 层级聚合（`artifacts-ref/layer-aggregate.json`，被测代码 `8381301b`，同机）：

| 层 | targets | 用例 | 墙钟（399 条记录含两遍） |
|---|---:|---:|---:|
| L1（纯单测） | 95 | 573+2 ign | 452.3 s |
| L2 | 9 | 42 | 22.1 s |
| L3（真库单域） | 34 | 111+1 ign | 260.9 s |
| L3/pg | 15 | 98 | 181.0 s |
| L4（事务/HTTP 全链路） | 56 | 370+10 fail | 543.3 s |
| L4/pg | 6 | 60 | 149.4 s |

DB 驱动层（L3+L4+两 PG 臂）合计 ≈ **1134.6 s**，占全仓一遍墙钟的绝对大头；其中每 target 的 DB 初始化（建库+迁移）是公共固定开销。

## 5. 目标态对比与可消除开销

目标态模型（每切片对齐 WP-1C-01/02 范式）：

1. **L2 InMemory 用例**：0 建库、0 迁移、0 sleep（WP-1C-01 实测 13 用例 0.14 s，`wp1c-token-store/03-performance-and-delivery-report.md:12`）。
2. **Contract MySQL 臂**：每 Store 1 库 + 1 次迁移（子场景唯一 key/tenant 隔离）。
3. **PG 臂**：每 Store 专用 PG 文件保持每用例唯一库（PG `CREATE DATABASE` 无法复用同一库名做并行隔离，且 PG 臂 CI-parity 只跑一遍），或同样收敛到 1 库 + 唯一 key 隔离（PG 无 TRUNCATE 顾虑时可用 schema 级清理；保守起步先维持每用例唯一库 + 新增 DROP 清理）。

| 项 | 现状（每全量遍） | 目标态（全部切片完成后） |
|---|---:|---:|
| MySQL 建库+迁移次数 | ~299 | ≈ Store 数 × 1（Contract）+ 白名单保留用例（估 ~30–60，随白名单规模浮动） |
| PG 建库次数 | ~61 | ≈ Store 数 + 白名单保留用例（估 ~15–30） |
| L2 用例 DB 依赖 | 无此层 | 零 DB（新增承载层） |

**直接可消除**：~240–270 次 MySQL 建库+全迁移/遍 + ~30–45 次 PG 建库/遍。按 WP-0 逐 target 实测的 DB 驱动层 1134.6 s（含两遍）与 L2 层 22.1 s/9 targets 的对比，理论上限可观；**但精确节省墙钟必须在每切片实施后同机同口径复测声明（纪律：不预估承诺）**。

## 6. 并行污染与共享环境约束

- 唯一库名 `test_<pkg>_<pid>_<uuid>` 保证并行安全（`common/mod.rs:63-68`），收口时**不得**改为固定库名 + TRUNCATE（共享库掩蔽并行污染，任务书红线）。
- 共享 Redis `36379` 当前带密码（与 WP-0 基线时"requirepass cleared"不同）；涉 Redis 测试（api-gateway blacklist）不在本轮 DB 收口范围，但重测/复测脚本需按当前实际凭据传 `REDIS_URL`。
- 残留库清理属于共享实例运维动作：建议进入 P1 后先做一次性清理（MySQL `DROP DATABASE` 1409 个 `test_%`、PG 155 个），再在 fixture 中加 best-effort DROP 收口增量。**该动作影响共享实例，须用户确认后执行。**
