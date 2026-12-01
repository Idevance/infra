# WP-LMMS-TEST-ARCHITECTURE-01 — 分阶段实施任务书

- 依据：`docs/superpowers/reports/2026-12-01-wp-lmms-test-architecture-01-audit.md`
- 审计基线：`main @ 17b8924e4d848a7bb7cbdbac32e36c766160fbd3`
- 当前阶段：规划完成，等待独立评审
- 范围边界：不降低测试覆盖率、不删除有价值测试、不改变生产行为；所有业务 Store 改造均独立验收

## 总体策略

**先把测试分层边界做正确，再把高价值业务规则从 SQL 中解耦；最后优化 CI 调度。**

不做“所有实体一个 Repository”的机械重构。每个业务 Store trait 必须由具体业务用例驱动，并有 Fake 与真实实现共享的 Contract Tests。

## WP-0 — Baseline & Classification Gate

- 优先级：P0
- 风险：低
- 生产代码：不改
- 目标：建立可重复、可信的全仓测试性能基线，并让每个测试目标有明确层级。

### 工作内容

1. 固定 commit、Rust toolchain、Node/Java toolchain、runner 类型和缓存状态。
2. 汇总 Cargo package、Rust unit test、Rust integration test、JS/TS、Java、E2E 的真实测试用例数。
3. 对每个 test target 采集 wall time、CPU time（可得时）、结果数、失败数。
4. 统计 fixture 调用次数：数据库创建、migration/schema 初始化、容器启动、临时文件/目录创建。
5. 统一测试层级 manifest，逐 test target 标记 L1-L5 和依赖能力。
6. 把未分类测试从 warning 升级为 CI error；对新增测试强制归类。
7. 记录 Linux CI；Windows 仅在仓库实际支持 Windows 测试的目标上作为附加基准，不虚构历史基线。

### 验收

- 测试用例数来自实际 test discovery，不以文件数替代。
- 所有测试目标都有分类和依赖标签。
- 至少 3 次暖缓存重复测量并报告中位数。
- 每个数据库/容器 fixture 的启动与 migration 次数可追踪。
- 只新增测试基础设施与文档，不改生产业务代码。

## WP-1 — Strict L1/L2 Logic Lane

- 优先级：P0
- 风险：低至中
- 生产代码：原则上不改；若测试暴露必须抽出的纯函数，另立小任务审批
- 依赖：WP-0

### 工作内容

1. 将 `scripts/test-logic.js` 拆为严格 L1/L2 的逻辑测试清单。
2. 从 L1/L2 移出 SQLite 相关目标：`query_macro_test` 中真实 SQLite 测试、`sqlite_fixture_test`、prue_backend SQLite tests。
3. 将 `file_service::local_storage_test` 移到 L3 filesystem adapter tests。
4. 保留真正不连接数据库/文件系统的 PURE、MEMORY、oneshot、wiremock 测试。
5. 检查所有 Fake 是否有确定性、隔离性、并发语义和错误注入；优先手写行为 Fake，不滥用 mockall。
6. L1/L2 job 显式断言无 DB env、无 Redis env；不启动 Docker；可在无 Docker daemon 的 runner 上通过。
7. 逻辑白名单及 infra 清单改成 fail-closed 分类：新增未分类测试必须失败。

### 验收

- L1/L2 在无 Docker、无 DB/Redis/Rabbit/Consul、无持久文件 I/O 环境执行成功。
- 所有原有断言保留；移出的 L3 测试仍执行且结果不丢失。
- 测试数量与迁移前对账，不能减少业务断言。
- 记录每个 L1/L2 package 的耗时。

## WP-2 — Store Contract Test Harness

- 优先级：P1
- 风险：中
- 生产代码：新增测试抽象为主
- 依赖：WP-0、WP-1

### 工作内容

1. 设计 Rust Store contract harness：以 trait 的最小操作集定义共享契约用例。
2. 每个 contract suite 可由 InMemory Fake 和真实 SQL adapter 分别运行。
3. 公共基础契约包括：不存在记录、创建/读取/更新/删除、重复写语义、排序分页（若接口提供）、错误语义。
4. 业务特有约束（事务、并发、唯一索引、租户隔离）不强行塞进通用 contract；在真实 Store integration tests 单独验证。
5. Contract suite 不依赖生产数据库连接；真实 adapter contract 在 L3 job 运行。
6. 明确 SQLite contract 不能替代 MySQL/PostgreSQL dialect contract。

### 验收

- 至少一个现有抽象（优先 Cache 或 Event/Outbox）接入统一 contract harness，证明结构可行。
- Fake 与真实 adapter 对共同契约有相同断言。
- 对真实数据库专属行为保留单独测试，不通过 Fake 假装覆盖。

## WP-3 — Token Service Business Store Slice

- 优先级：P1（预期收益最高）
- 风险：中高
- 生产代码：局部业务边界重构，必须保持行为不变
- 依赖：WP-2

### 候选范围

优先从 bootstrap/grant 业务中选择一个垂直切片，不一次覆盖整个 token-service：

- Bootstrap token 管理业务规则；
- Service JWT grant 的授权/撤销/幂等规则；
- Refresh/revoke 业务状态流转。

### 工作内容

1. 审查当前 service/repository SQL 调用，明确“业务决策”与“数据库保证”边界。
2. 设计最小 trait，例如 `BootstrapTokenStore` 或 `ServiceGrantStore`，仅包含该用例实际需要的操作。
3. 实现 InMemory Fake，支持确定性 seed、查询、更新、错误注入。
4. 将纯业务规则测试迁至 L2 Fake。
5. 保留真实 MySQL/PostgreSQL 的唯一约束、事务原子性、锁、并发、migration 测试。
6. 生产 Sqlx adapter 只做行为等价的封装，不改变 SQL、事务范围、锁顺序或错误语义。

### 验收

- 新旧业务测试断言逐项映射，无覆盖丢失。
- Fake 与 Sqlx adapter 通过共同基础 contract。
- 事务/并发/唯一约束仍有真实数据库测试。
- 生产 API 与行为兼容；无未授权 schema/migration 改动。
- L2 的同类业务测试不再启动 MySQL。

## WP-4 — IAM & Notification Business Logic Slices

- 优先级：P2
- 风险：高
- 生产代码：局部重构
- 依赖：WP-2；WP-3 的实践复盘

### IAM 候选

- Permission / membership / tenant policy；
- 角色授予与撤销决策；
- 用户状态与密码策略。

### Notification 候选

- RecipientResolver / announcement targeting；
- 消息状态与投递决策；
- consumer handler 的业务结果。

### 约束

- 租户隔离、权限边界、事务一致性、projection freshness、消息 ack/retry 必须保留真实基础设施验证。
- 复用已有 Event/Outbox traits，不为每张表新建 Repository。
- 只把决策规则和状态机移入 L2；DB 查询本身仍由 L3 覆盖。

### 验收

- 业务规则可由 Fake 完整执行。
- MySQL/PG 隔离与事务测试保留。
- RabbitMQ ack/retry/redelivery 真实集成测试保留。
- 没有通过缩小测试数据或减少断言获得速度。

## WP-5 — Filesystem / Cache / Rate Limit Adapter Boundaries

- 优先级：P2
- 风险：中
- 生产代码：局部抽象，复用已有 trait
- 依赖：WP-2

### 工作内容

1. File service：用 ObjectStore Fake 测元数据、授权、路径决策；真实 LocalStorage 测试验证路径穿越防护、权限、原子写、临时文件清理。
2. Cache：复用 `Cache` + `MemoryCache`；为 Redis adapter 补充 TTL、序列化、断连、连接复用 contract。
3. Rate limit：把窗口/计数判定提取为纯规则（若现有实现尚未分离），注入 Clock；Redis incr/expire 原子性留 L3。
4. Event/Outbox：Fake 验业务发布决策；真实 SQL transaction + broker delivery 保留 L3/L4。
5. HTTP：wiremock 验请求契约；少量真实 reqwest client 行为测试覆盖 timeout/TLS/连接池。

### 验收

- L2 业务逻辑无文件、Redis、网络依赖。
- adapter contract 覆盖关键错误与 TTL/原子行为。
- 不改变生产依赖的语义与失败策略。

## WP-6 — CI Pipeline & Concurrency Consolidation

- 优先级：P1
- 风险：中
- 生产代码：不改
- 依赖：WP-0、WP-1；可与 WP-2 并行规划

### 目标 Pipeline

| Lane | 触发 | 覆盖 |
|---|---|---|
| L1/L2 fast | 每个 PR、main push | 严格无 I/O 逻辑测试 |
| L3 SQLite | PR（相关模块）/ nightly | SQLite adapter/fixture |
| L3 MySQL + PostgreSQL | PR 必要矩阵 + nightly 完整矩阵 | 方言、约束、迁移、事务、并发 |
| L3 Redis/Rabbit/Consul | 相关模块 PR + nightly | adapter 与 broker contract |
| L4 Integration | 相关模块 PR + nightly | API/Application/DB/Outbox 组合 |
| L5 E2E | smoke 按需；全量发布前 | 真实系统关键路径 |

### 工作内容

1. 对 GitHub Actions workflow/ref 设置 concurrency group；PR 更新取消过时 run。
2. push 到 main 时，对同一 workflow 的旧 SHA run 取消或避免重复触发；不能让旧 commit 阻塞最新 commit。
3. 检查 `core-crates` 与 `logic-tests` 重复目标，避免相同 package 在不同 workflow 重复编译/测试。
4. 将 Dialect Matrix job 分组按真实关键路径优化；保留所有方言和服务覆盖。
5. 统一 cargo cache key 策略；测试失败仍保存可复用依赖缓存，但不要共享不兼容 feature artifact。
6. 统一上传测试 timing summary/JUnit artifact。
7. GitLab 与 GitHub 不应对同一提交重复跑同等昂贵全量矩阵，明确一个主门禁、另一个承担差异职责。

### 验收

- PR push 更新后过时 workflow 自动取消。
- 相同 package/test target 不在无必要的多个 workflow 重复执行。
- 关键方言/服务覆盖不减少。
- CI 总 runner-minutes 与关键路径 wall time 同时报告；不能只看 wall time。

## WP-7 — E2E Governance & Coverage Reconciliation

- 优先级：P3
- 风险：中
- 生产代码：不改
- 依赖：WP-0、WP-6

### 工作内容

1. 保留 smoke 与 full E2E 两级。
2. 按 API/service 变更范围触发必要 smoke；完整 E2E 在 nightly/release 执行。
3. 将 load tests 与 E2E 分开调度，不作为普通 PR 默认门禁。
4. 为 L1-L5 建立覆盖映射，确认业务规则由 L1/L2 覆盖、关键集成由 L3/L4 覆盖、用户旅程由 L5 覆盖。
5. 对重试用例记录首次失败与重试通过，不让 retry 掩盖 flaky tests。

### 验收

- 关键用户旅程仍被 E2E 覆盖。
- 不重复用 E2E 测大量已由 L1/L2 覆盖的边界规则。
- flaky/retry 统计可追踪。

## 执行顺序与依赖图

```text
WP-0 Baseline & Classification
   |
   +--> WP-1 Strict L1/L2 Lane
   |
   +--> WP-2 Store Contract Harness
            |
            +--> WP-3 Token Service Slice
            |
            +--> WP-4 IAM & Notification Slices
            |
            +--> WP-5 Filesystem / Cache / Rate Limit
   |
   +--> WP-6 CI Consolidation
            |
            +--> WP-7 E2E Governance
```

## 总体验收门槛

- 所有现有业务断言可追溯；没有以 skip/ignore 或减少断言换速度。
- L1/L2 无数据库、文件持久 I/O、Docker、外部网络。
- 所有真实 Store/adapter 有 L3 测试；Fake 与真实实现共享基础 contract。
- MySQL/PostgreSQL 差异、事务、唯一约束、并发和迁移验证保留。
- CI 分层后，覆盖率不降低，重复工作减少，Runner-minutes 和关键路径耗时均有实测改善。
- 所有生产代码改动有独立设计/评审/验收，不在本审计任务中直接实施。
