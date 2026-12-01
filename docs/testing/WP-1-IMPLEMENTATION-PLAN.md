# WP-1 实施计划（数据访问抽象与 Mock 改造）

> 依据：WP-0 四份文档的实测与代码实证。所有耗时收益为**预估**〔估〕，交付时按 WP-0 同口径复测校准。
> 约束继承：不删测试、不改断言语义、低并发原则（不引入 mockall/复杂并发控制）、forward-only。

## 0. 总体思路

以 **token-service 为样板服务**（最大 255 用例 + 最重的每用例迁移），完成一条"Store trait + InMemory 实现 + 业务测试 L2 化"的完整纵切；数据库迁移治理作为独立、可延期实验，不与 Store 抽象绑定，验证手法后再横切 iam / notification / file。libs 侧与 CI 侧做低风险伴行改造。

## 1. 建议增加的接口清单（具体到 crate::模块）

| # | 接口 | 位置 | 形态 | 覆盖的现有 SQL 入口 |
|---|---|---|---|---|
| 1 | `trait TokenStore`（或按域拆 `OAuthClientStore`/`GrantStore`/`RevokeStore`/`AuthCodeStore`/`RefreshStore`） | `services/token-service/src/store/mod.rs`（新） | async trait；svc 函数改收 `&impl TokenStore` 或 `Arc<dyn TokenStore>` | `db.rs` 内 oauth_client/revoke/refresh/auth_code/service_jwt_grant 各 `svc_*` 的 SQL 段 |
| 2 | `struct MySqlTokenStore(DbPool)` | `src/store/mysql_store.rs`（新） | 现有 SQL 原样迁入，行为零变化 | 同上 |
| 3 | `struct InMemoryTokenStore` | `src/store/in_memory.rs`（新；通过独立 test-support crate 或显式 `test-kit` feature 暴露给 integration tests，禁止仅依赖库 crate 的 `#[cfg(test)]`） | HashMap/BTreeMap + Mutex；TTL 用注入时钟（仿 `common_cache::NowMsFn`） | — |
| 4 | `trait IamStore` | `services/iam-service/src/store/mod.rs`（新） | 同 1 | permission/tenant/role/internal membership 查询段 |
| 5 | `trait NotificationStore` | `services/notification-service/src/store/mod.rs`（新） | 同 1；注意 `welcome_consumer` 的"同事务 outbox 入队"需把 `OutboxRepo::enqueue` 保留在调用侧组合 | announcement/membership 投影 SQL 段 |
| 6 | `trait FileStore`（可选，P2） | `services/file-service/src/store/mod.rs` | file 的 query/isolation 断言与 SQL 过滤强耦合，收益低、后置 | query_files SQL 段 |
| 7 | `struct SharedTemplatePool`（工具） | `libs/common-db/src/test_kit/`（扩展） | `create_from_template(url, template)`：首阶段仅评估 PG `CREATE DATABASE ... TEMPLATE`；MySQL 方案保持禁用，除非完成隔离/恢复专项验证 | 各 `tests/common/mod.rs` 的 `spawn_mysql/spawn_db_env` |

## 2. 建议增加的 In-memory 实现清单

| 实现 | 对应接口 | 语义要点 | 服务对象 |
|---|---|---|---|
| `InMemoryTokenStore` | TokenStore | 唯一约束冲突返回与 DB 同错误码；TTL 过期用注入时钟（revoke/auth_code 需要）；一次性消费用 `HashMap::remove` 原子语义 | token revoke/refresh_marker/auth_code/oauth_client/grant 系 L2 |
| `InMemoryIamStore` | IamStore | INSERT…RETURNING 语义以返回构造值替代；DuplicateTenant 等错误码对齐 | iam tenant_register/permission_create/internal 系 |
| `InMemoryNotificationStore` | NotificationStore | deliveries/outbox 行为内存表；幂等键 Set | ntf publish/recipient/membership/tenant_security/welcome |
| （已有）`MemoryCache`/`MockTransport`/wiremock/RESP2 FakeRedis | — | 保持，作为接口风格参照 | — |

## 3. 需要 Mock 化的业务测试清单（测试文件级，当前已映射 88 用例；不得沿用 114 作为确认数量）

**第一批（token-service 样板纵切）**：
- `tests/revoke_test.rs`（4）`tests/refresh_marker_test.rs`（3）`tests/auth_code_test.rs`（5）
- `tests/oauth_client_test.rs`（13）
- `tests/service_jwt_grant_test.rs` 中矩阵语义子集（~12；原子性/DB 互斥子集留在 L4）

**第二批（iam + notification）**：
- iam `tests/permission_create_test.rs`（1）`tests/tenant_register_test.rs`（5）
- iam `tests/internal_users_test.rs`（6）`tests/internal_membership_test.rs`（7）的 seed/投影断言子集（HTTP 路径保留 L4）
- ntf `tests/announcement_publish_test.rs`（7）`announcement_recipient_test.rs`（5）`membership_projection_test.rs`（8）`announcement_tenant_security_test.rs`（9）`welcome_consumer_test.rs`（3）

**候选数量核算**：第一批 token = 4+3+5+13+12 = 37；第二批 iam/notification = 1+5+6+7+7+5+8+9+3 = 51；合计 88。WP-0 优化分析原称 114，尚有 26 例没有文件/测试函数级映射；在补齐之前不得把 114 用于覆盖率或收益验收。

**改造形态（关键约束）**：原文件**不删不改断言**——L2 版本为新增文件（如 `revoke_inmemory_test.rs`）或同文件内 `cfg` 分池；原 DB 版本在 WP-1 治理迁移后降频（CI 分层矩阵中仍全量跑）。若 trait 语义与 DB 有偏差，**以 DB 版失败为准修 InMemory，绝不放宽 DB 断言**。

## 4. 必须保留真实数据库的测试清单（永不出 L3/L4）

- 方言/映射矩阵：6 个 `pg_roundtrip_test.rs`（token/iam/audit/file/ntf/prue）、file `pg_correctness_test.rs`、token `pg_grant_unique_test.rs`/`mysql_grant_unique_test.rs`
- 迁移语义：token `migration_marker_test.rs`、iam `bootstrap_migration_recovery_test.rs`、common-db `pg_migration_test.rs`/`dbpool_test.rs`/`pg_test.rs`/`query_macro_test.rs`/`sqlite_fixture_test.rs`
- 并发/原子性：token `bootstrap_v008_concurrency_test.rs`(+pg)、`ensure_grants_atomicity_test.rs`、`service_jwt_grant_atomicity_test.rs`
- outbox/事件存储：common-event `outbox_repo.rs`/`outbox_pg_test.rs`/`enqueue_writes_trace_id_to_db.rs`/`rabbit_integration.rs`/`consumer_redelivery.rs`/`ephemeral_subscribe.rs`/`perm_epoch.rs`、audit `login_risk_test.rs`
- 业务-DB 合取路径：token 管理面/admin/web 全系、iam bootstrap 系/tenant_isolation/tenant_hardening/permission_changed/user_roles_assign/outbox_archive、file tenant_isolation/upload_hash/query_files、ntf rest_handler_test（双方言）
- **迁移治理豁免**（必须独立库，不参与共享库+清理）：migration_marker、bootstrap_migration_recovery、v008 系、atomicity 系、grant_unique 系

## 5. 需要拆分的测试项目

| 项 | 现状 | 拆分 |
|---|---|---|
| token `bootstrap_seed_config_test`（8） | 混文件 I/O 与 DB 语义 | 文件解析用例下沉 L1（seed_pairs 免落盘），DB 转换/兜底读留 L3 |
| token `api_key_test`（3） | HTTP 起 app 但断言 CRUD | svc 直调化（L3），HTTP 鉴权子集并入 `api_key_auth_test` |
| file `query_files_test`（12） | HTTP 与 service 层混装 | 后 3 例 service 子集去 router；HTTP 9 例留 L4 |
| iam `tenant_hardening_test`（2） | 用例 1 纯 JWT 解析 + 用例 2 全链 | 用例 1 移入 src 内嵌 L1 |
| api-gateway `integration_test.rs`（6） | 全 fake，零真实装配 | 改造为真实 `create_app` 冒烟（L4）+ 保留纯 fake 逻辑断言（L2） |

## 6. 测试目录结构调整（可选，P2）

建议（**不移动文件也能跑**，纯可读性收益，放最后做）：
```
services/<svc>/tests/
  persistence/   # L3（SQL 语义/迁移/方言）
  integration/   # L4
  inmemory/      # WP-1 新增 L2
```
cargo 语义不变（`tests/persistence/foo.rs` 仍是独立 target）。前置依赖：`check-db-naming.js`、`include_str!` 相对路径、`tests/common/mod.rs` 引用路径核对；PR 里一次性移动 + CI 门禁跑通。**优先级最低**，可整批不做。

## 7. 建议的 CI 执行结构

见 `WP-0-OPTIMIZATION-ANALYSIS.md` §6 矩阵（t0 gates → t1 L1 → t2 L2/JS/Java → t3 L3 双方言 → t4 L4 按服务 3 路 matrix → t5 E2E 维持 GitLab staging）。硬性要求：每个 job 显式 `Swatinem/rust-cache` key（matrix 下 key 缺失导致缓存逐出为已发生教训）；PG job 独立 key；`fail-fast: false`。

## 8. 每项改造预计减少的测试耗时〔估〕

| 改造 | 本地一轮 | CI 关键路径 |
|---|---:|---:|
| token 批 L2 化（37 例） | -2 min | token job -1.5 min |
| iam+ntf 批 L2 化（~77 例） | -3 min | iam/rest job -2 min |
| PG TEMPLATE 建库 | PG 臂 -2.5 min | t3-pg -2 min |
| MySQL 共享库+清理（未经验证，暂不计入收益目标） | 不计 | 不计 |
| common-event 容器 OnceCell | （CI 内）-1.5 min | t3-mysql -1.5 min |
| sleep→注入时钟 | -10 s | 微 |
| 合计 | 1 278.6s → **≈600-750s** | 关键路径 3m20s → **≈2m**〔估〕 |

## 9. 风险与回归验证方法

| 风险 | 缓解/验证 |
|---|---|
| Store trait 抽取改变 SQL 行为 | SQL 原样迁移不重写；抽取后**先跑原 L3/L4 全绿**作为锚点；抽样突变验证（改一行为→必红，本仓已有成熟手法） |
| InMemory 与 DB 语义漂移（TTL/唯一约束/RETURNING） | 每个 L2 用例在两侧同语义断言；错误码一一映射；首月 L2 与 L3 双跑（CI 两侧都跑） |
| 共享库清理不彻底导致用例间污染 | 默认禁止跨用例共享可变 MySQL schema。任何共享方案必须先提供 target 级数据依赖清单、并发模型、事务/外键/触发器/唯一约束/全局状态分析、失败清理与崩溃恢复证明；在独立 PR 中做实验，隔离验证至少 20 次串行 + 20 次并行重复，且故障注入后无残留。未通过不得启用 |
| PG TEMPLATE 与生产建库路径漂移 | TEMPLATE 仅测试路径使用（test_kit）；生产 `ensure_schema` 路径不动 |
| include_str/路径断裂（目录调整） | 目录调整放 P2 且单 PR；`cargo test --workspace` 全量门禁 |
| CI 缓存逐出（10GB 上限） | 显式 key；PG/默认臂分 key |

## 10. 推荐实施顺序与依赖

| 阶段 | 内容 | 依赖 | 预估工作量 |
|---|---|---|---|
| **WP-1a 工具链清障**（先行，半天） | 修 `services/token-service/package.json` test 死链；裁决 `check-pg-migrations` fixture（补文件或删用例）；删/改 `provider_test` 死 target；`common-log` 零断言用例与 ratelimit 同义反复用例修复 | 无 | 小 |
| **WP-1b 低风险伴行**（半天） | common-event 4 文件容器 OnceCell 化；SqliteFixture 迁移文本缓存；token seed_config/digest 免落盘 3 例 | 无 | 小 |
| **WP-1c token 样板纵切**（2-3 天） | TokenStore trait + MySql 迁移（SQL 原样）+ InMemory + 第一批 3 文件 L2 化 → 复测 → 扩 oauth_client/grant | WP-1a | 中 |
| **WP-1d 横切 iam/ntf**（3-4 天） | IamStore/NotificationStore + 第二批清单 | WP-1c 手法确认 | 中 |
| **WP-1e 迁移治理**（2 天） | PG TEMPLATE 独立实验；MySQL 数据复用方案不在本阶段承诺范围 | WP-1c/d（L2 已减负后再治理，风险面更小） | 中 |
| **WP-1f CI 分层矩阵**（1 天） | §7 矩阵落地 + cache key 显式化 | WP-1c/d（L2 白名单就绪） | 小 |
| **WP-1g（可选）** | file Store、目录结构调整、api-gateway 真实装配改造 | 上全部 | 小 |

> 完成判据：默认臂一轮实测 ≤750s、PG 臂 ≤250s〔估，以复测为准〕；全部原用例语义保持可执行且通过；无测试删除/弱化（`git diff` 审查 + 用例计数不降）。
