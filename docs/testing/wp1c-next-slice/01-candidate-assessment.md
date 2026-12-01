# WP-1C-03 Stage A — Store 候选评估

**状态：READY FOR INDEPENDENT REVIEW（WP-1C-03-STAGE-A-FIX1 修订）**
**评估基线（交付分支）：** bd5722f8ea0b9c0132f376bd15af72ba0802487f（2026-12-02 核验为 github/main HEAD）
**WP-0 原始基线：** 10800bcc9f0f69873ce811df8773369c6e86e2b9（test/wp0-test-inventory-baseline）
**WP-0 权威证据基线（R1）：** 984be8f5c3dd5d4cda3c2c3cf5c3057fc4e8f146（同上分支，PR #49 合并提交，未合并到 main）
**WP-0 被测代码 commit：** 8381301bf336fa15026863416068c52aa19fc703（现 main 的祖先）
**范围：** 仅修订评估与架构文档；未修改生产代码、测试代码、Cargo 配置或 CI。

## 1. 结论

**推荐 Candidate C：在 token-service 内新增独立的 OAuthClientStore 纵切。**

它必须是独立领域接口，不得把 OAuth Client CRUD、列表和 secret 管理塞入 WP-1C-01 的 TokenStore。现有 TokenStore 继续只负责 revoked JTI、refresh marker、authorization code。

理由：
1. OAuth Client 是边界清晰的单表持久化域，当前 service 直接依赖 DbPool，适合隔离存储依赖。
2. 现有 13 个用例中，11 个是 DB 驱动行为断言，2 个是纯随机 ID/secret 生成断言；可将业务行为断言迁移到 InMemory，并以较小的 MySQL/PostgreSQL Contract 覆盖真实 SQL。
3. 相比 Membership Projection，不涉及 SELECT FOR UPDATE、事件顺序、批量替换事务或 MySQL/PG JSON 数组删除语义分歧。
4. 相比 IAM 注册，不跨 tenant/user/role/outbox 多表事务；相比 Service JWT Grant，不触碰授权变更与审计的同事务原子性。
5. 不需要新增服务间依赖或改变 API、数据库 schema、迁移版本。

**不推荐 Candidate A 作为本轮下一纵切**，不是因为它不值得抽象，而是并发与双方言语义复杂度明显高于本轮收益。

## 2. 证据链与统计口径（FIX1 重建）

### 2.1 权威来源与获取方式

WP-0 文档与执行 artifact **不在**交付分支、不在基线 `bd5722f8`、也不在 `github/main`（2026-12-02 核验 main HEAD 同为 `bd5722f8`）。它们只存在于未合并分支 `test/wp0-test-inventory-baseline`，因此不得表述为“main 已有证据”。

| 来源 | 仓库 / 分支 / commit | 关键路径 | 获取方式 |
|---|---|---|---|
| WP-0 原始盘点、分类、性能基线、优化分析、WP-1 计划 | `github.com/luqizheng/lmms.git` / `test/wp0-test-inventory-baseline` / `10800bcc9f0f69873ce811df8773369c6e86e2b9` | `docs/testing/WP-0-TEST-INVENTORY.md`、`WP-0-TEST-CLASSIFICATION.md`、`WP-0-PERFORMANCE-BASELINE.md`、`WP-0-OPTIMIZATION-ANALYSIS.md`、`WP-1-IMPLEMENTATION-PLAN.md` | `git fetch https://github.com/luqizheng/lmms.git test/wp0-test-inventory-baseline` 后 `git show 10800bcc:<path>` |
| R1 独立复审更正（本次采用的权威口径） | 同上分支 / `984be8f5c3dd5d4cda3c2c3cf5c3057fc4e8f146` | `docs/testing/WP-0-R1-INDEPENDENT-REVIEW-CORRECTIONS.md` | `git show 984be8f5:docs/testing/WP-0-R1-INDEPENDENT-REVIEW-CORRECTIONS.md` |
| 逐 target 原始执行 artifact | 同上分支 / `10800bcc` 与 `984be8f5` 中内容一致 | `docs/testing/artifacts/execution-baseline-{token_service,notification_service,iam_service}.{md,json}`、`execution-baseline-ALL.{json,csv}`（399 条）、`layer-aggregate.json`、`machine-env.json` | `git show 984be8f5:<path>`；blob 校验：`token_service.md=7dcd9970…`、`notification_service.md=1a367e7c…`、`layer-aggregate.json=7257b9dd…` |
| 逐文件分类原始报告 | 同上分支 / R1 | `docs/testing/artifacts/classification-notes/{token-api-gateway,iam-audit-file,ntf-prue-sdk-nonrust}.md` | `git show 984be8f5:<path>` |
| 被测代码 | `github.com/luqizheng/lmms.git` / `main` / `8381301bf336fa15026863416068c52aa19fc703` | 仓库源码与 `services/token-service/tests/*` | `git show 8381301b:<path>`；`git merge-base --is-ancestor 8381301b bd5722f8` 为 true |

### 2.2 R1 基准 `984be8f5` 核验结果

- `984be8f5c3dd5d4cda3c2c3cf5c3057fc4e8f146` 是 merge commit：`Merge pull request #49 from luqizheng/review/wp0-inventory-corrections-r1`，父提交为 `10800bcc…`（原始盘点）与 `7abe25d7…`（R1 更正系列末提交）。
- R1 只校准统计与方案文档：`10800bcc..984be8f5` 的 artifact 差异仅为 `classification-notes/ntf-prue-sdk-nonrust.md` 两行；`execution-baseline-token_service.md`、`execution-baseline-notification_service.md`、`layer-aggregate.json` 的 blob ID 在两 commit 中一致。因此候选 target 时间可直接回溯到原始 artifact，未被 R1 改写。
- 原始执行条件（`artifacts/machine-env.json`）：被测代码 `8381301b`、Windows 11 / Ryzen 9 9950X / 31.1 GB / rustc+cargo 1.100.0、`CARGO_BUILD_JOBS=4`、共享 MySQL `127.0.0.1:33306` / Redis `36379` / PG `5434`；每 target 串行两遍 pass1（进程冷）/ pass2（热）。
- 本次回查：`git grep -E '^#\[(tokio::)?test' 984be8f5 -- <file>` 得到 OAuth Client 13、Membership 8、`internal_users` 6、`internal_membership` 7、`permission_create` 1、`tenant_register` 5、Service JWT Grant 21、Atomicity 16（8 MySQL + 8 PG），与 R1 分类文档一致。

### 2.3 R1 与原 WP-0 口径差异及采用 R1 的理由

| 项 | `10800bcc` 原口径 | R1 口径 `984be8f5` | 采用 R1 的理由 |
|---|---|---|---|
| 可 Mock 候选 | 约 114 例 | 88 例（第一批 37 + 第二批 51，逐文件映射） | 114 缺 26 例的文件/函数级映射，不可作为验收数 |
| L1 | 88 targets / 532 用例 | 95 targets / 573 通过 + 2 忽略 | 以 `layer-aggregate.json` 为准 |
| L4 默认臂 | 560.7 s / 44% | 543.343 s / 42.5% | 以原始聚合重新计算（543.343 / 1278.638） |
| InMemory 可见性 | 库 crate `#[cfg(test)]` 可供 integration tests 导入 | 独立 test-support crate 或显式 `test-kit` feature | 库 crate 的 `cfg(test)` 不传递到独立 integration test |
| MySQL 复用 | 默认共享库 + TRUNCATE | 默认禁用，须先完成隔离/恢复专项证明 | 低并发不等于可牺牲用例间隔离 |
| Java / JS / E2E | 声明数与执行数混用 | 分开记录（Java 本轮执行 30；JS 227 可执行 + 7 不可执行；E2E ≈245 未执行） | 避免把静态声明当实测通过 |

候选级用例数、层级与 target 墙钟未被 R1 改写；本次已逐项回查原始 artifact 与测试函数计数后统一升级到 R1 口径。

### 2.4 统一比较规则

- **测试数量**：静态测试函数数（`#[test]` / `#[tokio::test]`），不把 PG 臂与默认臂相加。
- **测试层级**：WP-0 每个 target 唯一主层级（L1–L4），不以是否使用 SQLite/Mock 单独判定。
- **target 墙钟**：原始 artifact 的 Pass 1 / Pass 2 毫秒值，含编译加载、建库迁移、固定 sleep 等 target 级成本，不等于单用例成本。
- **可节省时间**：只有实施后同机、同 commit、同 features、同串行参数复测的差值才可声明；当前均为“暂不承诺/预估”。

## 3. 候选比较

| 候选 | 测试数量与层级（R1 口径） | target 墙钟 Pass 1 / Pass 2（实测） | 证据来源 | 主要边界 / 风险 | 结论 |
|---|---|---|---|---|---|
| A. Notification Membership Projection | 8 用例，L3（`membership_projection_test`） | 14,843 / 7,065 ms | `execution-baseline-notification_service.md`；`classification-notes/ntf-prue-sdk-nonrust.md` | 行锁、事件时间、全局 user_id 主键、JSON 数组方言差异、替换事务 | 暂缓 |
| B. IAM 低事务复杂度逻辑 | `internal_users` 6 + `internal_membership` 7 + `tenant_register` 5（L4），`permission_create` 1（L3），共 19 | 单 target 见 IAM artifact；WP-0 Top-15：28.3 s / 32.5 s / 22.3 s（分别为前三项 Pass 1） | `classification-notes/iam-audit-file.md`；`WP-0-PERFORMANCE-BASELINE.md` §3 | 边界不集中；认证/HTTP/SQL 混合；注册事务不可内存替代 | 不选 |
| C. Token OAuth Client | 13 用例，L3（11 DB 驱动 + 2 纯函数） | 9,879 / 8,850 ms | `execution-baseline-token_service.md`；`classification-notes/token-api-gateway.md` | 单表 CRUD、分页过滤、secret hash 更新、默认数据 seed；JSON/JSONB、LIKE wildcard/collation、更新时间 | **推荐** |
| D. Token Service JWT Grant | `service_jwt_grant_test` 21（L4）；Atomicity 8 MySQL + 8 PG（默认臂只跑 8 MySQL） | 20,724 / 15,109 ms；Atomicity 9,026 / 5,334 ms | `execution-baseline-token_service.md`；`classification-notes/token-api-gateway.md` | 授权判定、系统 grant bootstrap、审计、事务与并发；唯一约束、FOR UPDATE、审计同事务、并发竞争 | 暂缓 |

> 比较口径说明：A/C 是单个 target 的两遍墙钟；B/D 由多个 target 组成，PG 臂默认臂分列，不做跨臂相加。以上墙钟均**不是**“可节省时间”；实际收益须实施后同环境复测。

### 3.1 Candidate A — Membership Projection

实际实现：
- services/notification-service/src/db.rs：apply_role_assigned、apply_role_unassigned、apply_dept_changed、replace_projection、resolve_users_by_scopes
- services/notification-service/tests/membership_projection_test.rs
- migrations/mysql 与 migrations/postgres 的 V003__ntf_membership_projection.sql

WP-0 将该 target 分类为 L3，8 个用例；Pass 1 14.843 秒，Pass 2 7.065 秒。测试启动 DB，覆盖 assign/unassign、dept 更新、乱序事件、bootstrap replace 和租户隔离。

关键风险：
- 每个事件方法均在事务内 SELECT last_event_at ... FOR UPDATE，再更新/插入；InMemory Mutex 只能验证逻辑串行，不能验证 SQL 行锁、隔离级别、死锁或提交/回滚。
- 乱序判定是严格 ts < current_ts 丢弃；ts == current_ts 仍会执行。InMemory 必须保留该边界，不能改成 <=。
- user_id 是主键，tenant_id 不是复合主键。事件更新的 SELECT/UPDATE 条件只按 user_id；已有行更新不会校验传入 tenant_id。InMemory 不得自行增加 tenant 校验，否则改变当前生产行为；该风险应另立业务决策。
- MySQL unassign 使用 JSON_SEARCH(..., 'one', ...) + JSON_REMOVE，只移除第一个匹配项；PG 使用 jsonb - text，移除所有同名数组元素。源码注释明确记录此差异。重复 assign 会追加重复项，因此重复事件序列下两侧并非完全等价。
- replace_projection 在单事务内 DELETE 当前 tenant 后逐行 INSERT，last_event_at 重置为 0。InMemory 可验证最终状态，不能验证失败时 DELETE/INSERT 的原子回滚。
- resolve_users_by_scopes 的 user scope 直接把 scope_id 加入结果，不查 projection，也不在该分支检查 tenant；role/dept 分支按 tenant_id 过滤。这是现有语义，不能在 Store 抽取时“顺手修正”。

若未来选择 A，必须把并发、重复 role、tenant key 与双方言差异列为显式 Contract/SQL 测试，不能用单一 InMemory Contract 声称覆盖 MySQL 与 PG 的全部行为。

### 3.2 Candidate B — IAM

实际测试依据：
- internal_users_test.rs：6 个 endpoint 用例；真实 Router/oneshot、service-JWT、tenant query 和 MySQL seed/查询。
- internal_membership_test.rs：7 个有效 endpoint 用例；验证 bootstrap 映射、primary dept、删除用户过滤、空结果、错误认证/audience。
- permission_create_test.rs：1 个 L3 用例，目的在于真实 MySQL 8.0 INSERT ... RETURNING 兼容性；完整 AppState 主要是测试脚手架。
- tenant_register_test.rs：5 个 L4 用例，验证 TenantService 注册流程、tenant/admin/role/permissions 与 outbox 结果。

tenant_register_test 的主要价值就是多表事务和 outbox 的真实持久化协作，不能整体替换为 InMemory。internal users/membership 的被测目标是 HTTP 认证与 SQL 查询组合，不是一个独立纯逻辑服务。将它们统一抽成一个 IAM Store 会横跨不同边界。permission create 只有 1 个 SQL 兼容性用例，不足以成为本轮 Store 纵切。

### 3.3 Candidate C — OAuth Client

实际实现：
- services/token-service/src/service/oauth_client_svc.rs
- services/token-service/src/models/oauth_client.rs
- services/token-service/tests/oauth_client_test.rs
- OAuth Client 表定义位于 MySQL/PG 的 V001__init.sql。

13 个测试包括：
- 11 个 DB 驱动用例：默认客户端 seed/find、seed 幂等、unknown lookup、insert、keyword/status/pagination list、patch update、unknown update、delete、reset secret、unknown reset、user_id/expiry insert。
- 2 个纯逻辑用例：client secret 长度/字符集、client id slug + 随机后缀。

WP-0 target 级实测：Pass 1 9,879 ms，Pass 2 8,850 ms。该时间包括 target 级运行成本；不能据此宣称 InMemory 一定节省 8.85 秒。

代码边界：
- find_by_id、insert、seed_default_clients、list、update、delete、reset_secret 均直接接收 &DbPool 并在 service 模块执行 SQL。
- 单表 token_oauth_clients，没有与其他表的多语句事务。
- seed_default_clients 先 COUNT；表非空即返回 0；空表时依次插入 4 个默认客户端。当前不是一个显式事务，不应擅自增加事务。
- update 先读完整 Client，再应用可选 patch，最后写回全部可更新字段；本轮不引入锁、版本号或并发更新策略。
- reset_secret 在 service 生成 40 字符随机 secret、计算 hash，再更新 hash 并返回明文；Store 只负责持久化 hash，不生成/返回明文凭据。
- list 将 keyword 包成 %keyword%，按 client_id/name LIKE 搜索，status 可选，page 最小 1、size clamp 到 1..=200，按 created_at DESC 排序，并独立执行 COUNT。InMemory 必须明确模拟 % / _，但不能假装跨 MySQL/PG collation 完全一致。
- permissions/grant_types 使用 sqlx Json；MySQL 列为 JSON，PG 列为 JSONB。PG 迁移注释说明 JSONB 是为 sqlx Json 参数类型匹配所需。该类型映射必须保留真实 PG 验证。
- MySQL V001 updated_at 有 ON UPDATE CURRENT_TIMESTAMP；PG 无该语法，现有 UPDATE 显式写 updated_at 以保持双方言行为。抽取不能改变更新时间写入。

该候选接口必须是 OAuth Client 专属 Store，不扩大 WP-1C-01 TokenStore。

### 3.4 Candidate D — Service JWT Grant

实际测试依据：
- service_jwt_grant_test.rs：21 个测试函数，覆盖正向/负向 audience grant、disabled grant、fail-closed、系统 grant seed/repair、并发 ensure、重启后状态、rotation 与系统 grant保护等。
- service_jwt_grant_atomicity_test.rs：8 个 MySQL 入口及 8 个 PG 入口；故障注入使 audit insert 失败，验证 grant 变更回滚；还覆盖行锁串行化、并发启停/删除与审计一致性。
- 实现散布于 models/service_jwt_grant.rs、service/routes 与事务 helper。

授权矩阵里可拆出少量纯决策逻辑，但主要测试仍包含真实 JWT、HTTP、grant SQL、启动引导与审计。Atomicity 测试的目的正是验证数据库事务和并发，不得改成 InMemory。整个 Grant 域会把 Store、事务 Unit of Work、审计写入和授权 API 混成一个过宽接口。

## 4. 优先级

1. **C — OAuthClientStore（本轮推荐）**：单服务、单表、无跨表事务；能把 11 个 DB 驱动行为测试转成 L2，同时保留精简 SQL Contract。
2. A — MembershipProjectionStore：收益可观，但需要先裁决/锁定 MySQL 与 PG 的重复 role 删除差异、全局 user_id 键和事务边界。
3. B — IAM：候选本身跨多个业务目的；应拆开评估，不能合并成一个 Store。
4. D — Service JWT Grant：审计与并发原子性占主导，暂不适合作为纯逻辑 Store 纵切。

## 5. 实测与收益估算

| 项目 | 数值 | 口径 |
|---|---:|---|
| OAuth Client target Pass 1 | 9,879 ms | WP-0 R1 artifact 实测（原始 artifact 未变） |
| OAuth Client target Pass 2 | 8,850 ms | WP-0 R1 artifact 实测（原始 artifact 未变） |
| OAuth Client DB 驱动测试 | 11 | 静态逐用例计数 |
| OAuth Client 纯逻辑测试 | 2 | 静态逐用例计数 |
| 可转为 L2 的候选行为场景 | 约 9–11 项 | 规划估算，最终以 Contract 拆分为准 |
| 可节省墙钟时间 | 暂不承诺 | 需实施后同机、同环境、同口径复测 |

不把 target 的完整 9.879 秒当作可节省时间：编译、启动、测试框架及保留的 SQL Contract 仍有成本。预期收益主要是将业务行为反馈从数据库初始化路径解耦，并允许 L2 job 无需 MySQL/PG 启动；实际时间收益由实施阶段复测确认。

## 6. 本阶段边界核对

本阶段仅评估代码与测试，未新增 Store、未改业务代码、未改测试、未改 Cargo/CI、未创建 PR。推荐方案进入独立复审后，再决定是否启动 WP-1C-03 实施。
