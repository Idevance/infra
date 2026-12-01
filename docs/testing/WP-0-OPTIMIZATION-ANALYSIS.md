# WP-0 瓶颈分析与提速机会（Optimization Analysis）

> 依据：`WP-0-PERFORMANCE-BASELINE.md`（实测）+ `WP-0-TEST-CLASSIFICATION.md`（代码实证）。
> 所有"预计"数字为**推测/预估**（基于实测单价的推演），标注〔估〕；实测数字标注〔测〕。

## 1. 瓶颈排序（默认臂一轮 1 278.6 s〔测〕的构成）

| # | 瓶颈 | 证据 | 量级〔测/估〕 |
|---:|---|---|---|
| 1 | **每用例全新建库 + 全量迁移**（V001-V008/12） | token 全部 MySQL 文件、iam 13/16、file/ntf 同构；单次 1.5-4s〔测〕 | ≈500 次/轮 ≈ **15-25 min 当量**〔估〕，是全部改造成本的最大单项 |
| 2 | **L2 缺席**：6/8 服务的业务逻辑断言压在真实 MySQL | 分类 §3 | 与 #1 同源；可消除的候选用例约 88〔静态清单计数，见 §3；须逐用例复核〕 |
| 3 | L4 首跑加载噪声（Defender 扫描嫌疑） | 5 个 lib/bin pass1 22-45s vs pass2 <0.6s〔测〕 | 单轮差值 ≈ **130 s**〔测，pass1-pass2 之差的零用例 target 部分〕 |
| 4 | testcontainers 每测全新容器（libs common-event 4 文件） | 分类 §6.2；OnceCell 共享已有正面样板 | 本机不可跑；CI 内每容器 30-60s〔估〕 |
| 5 | 固定 sleep（TTL 2s×3 文件、resilience 0.4s、login_risk 2s+10s 轮询） | 代码 grep 实证 | ≈ **8-10 s/轮**〔测级〕 |
| 6 | RSA-2048 生成（debug -O0） | keystore 41×、issuer 10×、jwt_test 8×、refresh 10×；单次 1-3s〔测，历史诊断〕 | ≈ **2-3 min**（已被 `[profile.dev.package.num-bigint-dig] opt-level=3` 部分缓解） |
| 7 | PG 臂重编译（每服务包 --features postgres 全链重编） | 首轮 target 墙钟 45s vs 热后 8s〔测〕 | CI 三路 matrix 已拆分缓解；本地约 +3-4 min〔测〕 |
| 8 | 编译本身（冷 19m32s） | 实测 | CI rust-cache 命中后非瓶颈；本机 -j4 硬约束 |

## 2. A. 数据访问抽象评估

**现状**〔代码实证〕：各服务 `svc` 函数直接持有 `DbPool` 并内联 SQL（token-service `db.rs` 单文件承载全部 SQL + `MIGRATIONS`；iam/ntf 同构）。业务逻辑测试因此必须连真库。

**建议引入**（详见 WP-1 计划 §1）：
- `trait XxxStore`（AsyncSendSync）——svc 层只依赖 trait；`MySqlXxxStore`/`PgXxxStore` 包装现有 SQL；`InMemoryXxxStore`（HashMap+Mutex，含 TTL 用注入时钟）。
- 样板已在本仓存在：`prue_backend/menu_config_service_test`（`sqlite::memory:` 测同一份服务层 SQL）证明"存储可替换"的边界划法可行；`common_cache` 的 trait 载体（MemoryCache/SharedRedisCache/TieredCache）是接口形态的正面样板。

**不引入**：mockall 派生宏（低并发原则：手写 InMemory 更透明）；跨服务 Saga/分布式事务类抽象（与工程原则无关且超范围）。

## 3. B. Mock / In-memory 候选清单（哪些测试可彻底离开 DB/磁盘）

**可 Mock 化候选〔代码实证 + 单价推演〕**——业务语义型断言，当前表内逐项合计 **88 用例**；原“114”缺少另外 26 个用例的文件级映射，不得作为已确认数量：

| 文件 | 用例 | 断言本质 | 预计收益/轮〔估〕 |
|---|---:|---|---:|
| token revoke_test / refresh_marker_test / auth_code_test | 12 | 幂等/过期/一次性消费语义 | ~40 s |
| token oauth_client_test | 13 | CRUD/分页/审计语义 | ~35 s |
| token service_jwt_grant_test（非原子性部分） | ~12 | 授权矩阵语义 | ~30 s |
| iam permission_create / tenant_register | 6 | 业务事务语义 | ~20 s |
| ntf announcement_publish/recipient/membership/tenant_security/welcome | 32 | 投递/投影/隔离/幂等语义 | ~90 s |
| iam internal_users / internal_membership（seed 断言部分） | 13 | 查询投影语义 | ~45 s |
| 合计 | 88（按表内条目相加） | | **≈ 4-5 min/轮〔估，需分阶段复测〕** |

**必须保留真实数据库**（SQL 语义即被测对象）〔代码实证〕：
- 全部 pg_roundtrip / pg_correctness / pg_grant_unique / mysql_grant_unique（方言与约束矩阵）
- migration_marker / bootstrap_migration_recovery / ensure_schema 幂等（迁移语义）
- bootstrap_v008_concurrency（行锁）、ensure_grants_atomicity / service_jwt_grant_atomicity（同事务原子性，触发器/表名注入）
- common-db 全套（dbpool/pg_test/pg_migration/query_macro/sqlite_fixture）、outbox_repo / outbox_pg / enqueue_writes / perm_epoch（存储中间件）
- tenant_isolation / tenant_hardening / announcement_tenant_security 的 DB 过滤路径、file upload_hash（存储+DB 全链）
- E2E 全部

**可消除磁盘 I/O**〔代码实证〕：file tests/common 每用例 TempDir（改 lazy 单例）≈ 40 目录/轮；iam tenant_isolation 私钥 tempfile（复用 include_str fixture+内存缓冲需 config 支持内存路径，属小改）；token digest/seed_config 2-3 例用 seed_pairs。合计 ≈ 5-8 s/轮〔估〕，顺手级。

## 4. C. Persistence 测试独立化评估

正面样板已存在：`pg_roundtrip_test` 系列 = 纯 SQL 直调、零 app 装配〔代码实证〕。
可复制该模式的目标：
- token `api_key_test`（3 例，核心是 CRUD+序列化却起 HTTP）→ 拆 svc 层直调；
- file `query_files_test` 后 3 例 service 层用例（setup 仍建完整 router）→ 去 router；
- iam `permission_create_test`（1 例，AppState 大半死重）→ 直调 service。
收益小（≈10 s/轮〔估〕），价值在**可维护性**（降低误读），建议随 WP-1 顺手做，不单列阶段。

## 5. D. Migration 重复执行治理（本阶段不实施）

方案空间〔按风险升序〕：
1. **PG TEMPLATE database**（低风险高收益）：预建 `template_<svc>` 模板库（迁移只跑一次），测试建库改 `CREATE DATABASE test_x TEMPLATE template_x`。PG 建库从 2-3s → <0.3s〔估〕。PG 臂 25 targets 全受益。
2. **MySQL 共享库 + 用例级清理**：对无 DDL/无全局锁语义的 target，每 target 一库、用例间 TRUNCATE（保持隔离不保持顺序无关者单列）。token/iam/file/ntf 的 L4 大头适用；migration_marker、v008、atomicity、bootstrap_migration_recovery 必须保持独立库〔清单见 WP-1 §4〕。
3. **MySQL 逻辑快照**（mysqldump 回放或 CREATE TABLE ... LIKE 批制）：工程复杂度高于收益（低并发原则：暂不推荐）。
4. **libs testcontainers 容器复用**：推广 `consumer_redelivery` 的 OnceCell+Mutex 模式到 outbox_repo/rabbit_integration/ephemeral_subscribe/perm_epoch（4 文件）。

## 6. E. CI 分层拆分建议（本阶段不实施）

现状〔workflow 实读〕：logic-tests（workspace --lib + 白名单）/ dialect-matrix（三方言 + services mysql + services-postgres 3-way）/ public-release（fmt/clippy/lib/SDK/gates）。

建议分层 job 矩阵（全部显式 rust-cache key——matrix 下 key 缺失导致的逐出问题已有教训）：

| job | 内容 | infra | 预计 |
|---|---|---|---|
| t0-lint-gates | fmt/clippy/5 门禁/test:logic --check | 无 | 快，先行短路 |
| t1-l1 | `cargo test --workspace --lib` + bins | 无 | ~2-4 min〔估〕 |
| t2-l2 | L2 白名单（InMemory 后新增）+ JS/Java | 无 | ~2 min〔估〕 |
| t3-l3-mysql | L3 MySQL 白名单 | mysql service | ~4 min〔估〕 |
| t3-l3-pg | L3 PG 白名单（--features postgres） | pg+mysql | ~4 min〔估〕 |
| t4-l4-\<svc\> | L4 按服务分组（token/iam/rest 三路，延续现 matrix） | mysql(+redis) | ~6 min〔估〕 |
| t5-e2e | tests/e2e（GitLab staging 已有，GitHub 可选 smoke） | 全栈 | 维持现状 |

关键收益不在单轮墙钟，而在：失败定位到层、便宜层先行短路、PG 臂不再整链重编（独立 cache key + 独立 job）。

## 7. 汇总：提速空间与归属

| 改造 | 归属 WP | 预计收益〔估〕 | 风险 |
|---|---|---:|---|
| L2 In-memory 化候选（当前映射 88 例） | WP-1 主体 | -4~5 min/轮 + CI 免 MySQL | trait 抽取回归面 |
| PG TEMPLATE 建库 | WP-1 | PG 臂 -2~3 min〔估〕 | 低 |
| MySQL 共享库+清理 | WP-1 后半 | -6~10 min/轮〔估〕 | 中（隔离语义需逐 target 裁决） |
| 容器 OnceCell 复用（common-event） | WP-1 顺手 | CI 内 -1~2 min〔估〕 | 低 |
| 加载噪声（Defender 排除目录/预热） | 环境侧，不入库 | -2 min〔测级推演〕 | 需本机管理权限 |
| sleep→注入时钟推广 | WP-1 顺手 | -8 s〔测〕 | 低 |
| CI 分层矩阵 | WP-1 | 墙钟持平但失败定位/短路收益大 | job 编排 |

> 合计：默认臂一轮 1 278.6 s〔测〕，WP-1 落地后预计 **≈ 600-750 s**（-45±5%〔估〕）；PG 臂 382.9 s〔测〕→ **≈ 250 s**〔估〕。以上均为预估值，WP-1 每阶段交付时以同口径复测校准。
