# WP-LMMS-TEST-ARCHITECTURE-01 — 全仓测试架构审计报告

- 审计日期：2026-12-01
- 审计基线：`main` @ `17b8924e4d848a7bb7cbdbac32e36c766160fbd3`
- 范围：全仓 Rust workspace、Node/TypeScript、Java SDK、E2E、GitHub Actions 与 GitLab CI
- 阶段：只读静态审计与规划；本报告没有修改生产代码、测试代码或 CI workflow
- 独立复审结论：**架构方向与风险边界可作为实施规划基线；本轮尚未满足“完整性能基线”验收。** 全仓测试用例 discovery、逐 target 分类、三次暖缓存计时、fixture/migration 运行时计数仍需 WP-0 实测，当前不得把文件数或历史局部数据表述为全仓基线。
- 结论：**已有可用的无基础设施逻辑测试体系，但测试分层仍混合了 SQLite、文件系统和业务逻辑；下一步应先校准分类和 Store seams，再按高收益业务域逐步迁移，而不是全仓机械 Repository 化。**

## 1. 执行摘要

### 1.1 主要结论

1. **已有 L1/L2 基础**：`cargo test --workspace --lib` 和 `scripts/test-logic.js` 已覆盖纯单测、内存 Fake、wiremock、oneshot Router 等不依赖外部服务的测试。
2. **逻辑测试入口的边界不够严格**：当前 `test:logic` 白名单把 SQLite（包括 `sqlite::memory:`）、临时文件及 LocalStorage 测试也纳入其中。它们没有外部 DB 服务依赖，但不符合本任务对 L1/L2“无数据库/无磁盘 I/O”的严格定义，应移至 L3 adapter/store 验证。
3. **业务服务与 SQL 耦合仍是主要结构性缺口**：`DbPool` 提供方言无关的连接入口，但并不等于业务 Store 抽象。部分服务的业务流程测试仍需启动 MySQL、建库、初始化 schema/migrations，适合优先评估局部 Store trait。
4. **已有抽象应复用**：`Cache`、`ObjectStore`、Event/Outbox repository traits、`PrincipalStateProvider`、`MigrationState` 等已提供替换点。Token blacklist 已有 InMemory + Redis 双实现思路，是可复用范例。
5. **真实数据库测试不能被 Fake 取代**：唯一约束、事务原子性、锁等待/死锁、隔离级别、迁移、SQL 方言和并发行为必须保留真实 MySQL/PostgreSQL 验证。
6. **CI 有重复与过度触发成本**：逻辑测试、Dialect Matrix、Core Rust Crate Tests、Public Release 等 workflow 在 PR/push 上并行触发；Dialect Matrix 自身包含 SQLite、MySQL、PostgreSQL 和服务级双方言测试。应以 workflow/job 级职责去重和 concurrency 收敛，而非减少测试断言。
7. **当前性能数据不完整**：仓库已有局部、可追溯实测，但没有一个统一的当前基线记录全部测试项目、用例数、各层耗时、迁移次数、文件 I/O 数和 Windows/Linux 对照。缺失项在本报告明确标为“未测”，不以估算填充。

### 1.2 全仓规模（基于 main 文件树的静态统计）

| 指标 | 统计结果 | 口径 |
|---|---:|---|
| Cargo manifests | 33 | 含根 workspace manifest，即 32 个子 package manifest |
| Rust integration-test 目录源文件 | 137 | `libs/*/tests/*.rs` 51 个，`services/*/tests/*.rs` 86 个；包含少量 common fixture 模块，不等于用例数 |
| libs/services Rust source 文件 | 285 | 静态文件数，不代表测试数 |
| 广义 test-like 文件 | 231 | 路径/命名启发式统计，含 E2E、SDK、脚本和样例，不等于测试项目数或用例数 |
| GitHub Actions workflow | 7 | `.github/workflows/*.yml` |
| Rust workspace 单元测试基线 | 228 passed / 0 failed | 2026-11-26 WP-TEST-01 设计记录的历史实测，基线 SHA 为 `28b3a0c8`，不是本次 main 的重新实测 |

说明：Rust 测试函数总数、所有 JS/TS/Java 测试用例总数、各测试二进制实际执行数，本次没有通过完整测试运行或 AST 统计重新核实；不能把文件数当作测试用例数。

## 2. 现有测试结构与分层

### 2.1 当前可识别的测试资产

| 现有资产 | 当前作用 | 建议分层 |
|---|---|---|
| Rust `src/**` 中 `#[cfg(test)]` | 纯函数、领域规则、模型和算法测试 | L1；若使用 Fake 则 L2 |
| `libs/*/tests/*.rs` 中 oneshot / Fake / wiremock | 进程内 Router、内存替身、HTTP adapter contract | L2；HTTP 协议 adapter 的独立测试可归 L3 |
| `scripts/test-logic.js` | PURE/MEMORY/SQLITE 白名单执行入口 | 拆分为严格 L1/L2 与 SQLite L3 子集 |
| `libs/common-db/tests/*` | SQL render、SQLite fixture、MySQL/PG dialect、migration | L3 |
| `services/*/tests/*` | 混合业务流程、真实 DB、Redis/Rabbit、文件存储、API 组合 | 逐文件/逐测试重新分类为 L2/L3/L4 |
| `tests/e2e/api/*` | 真实 API Gateway 与服务环境的数据驱动端到端流程 | L5 |
| `tests/load/*` | 压力与负载场景 | 独立性能验证，不并入常规 L1-L4 |
| SDK JS/TS/Java/Rust tests | SDK 序列化、错误分类、HTTP client 与契约测试 | L1/L2/L3，按是否真实网络拆分 |

### 2.2 当前 Logic Tests 白名单

`scripts/test-logic.js` 已提供两阶段执行：

- A：`cargo test --workspace --lib -j <jobs>`。
- B：按 package 白名单运行 `--test <file>`。
- 显式清除 `TEST_MYSQL_HOST`、`TEST_MYSQL_PORT`、`TEST_PG_URL`、`REDIS_URL`、`DATABASE_URL`，避免本机环境污染。
- 自动使用仓库 vendor 的 Swagger UI zip，避免构建期外网下载。
- `--check` 检查白名单文件存在性，并对部分未分类文件发出警告。

该设计是有价值的基础，但目前把 PURE、MEMORY、SQLITE 合并为一个“no infra”集合。**“无外部数据库服务”不等于“无数据库/无磁盘 I/O”**，与本任务定义的 L1/L2 边界不同。

### 2.3 严格分层建议

| 层级 | 应包含 | 不应包含 |
|---|---|---|
| L1 Unit | 纯函数、领域对象、算法、序列化纯转换、注入时钟/随机源后的规则 | DbPool、SQLite、文件、网络、Docker |
| L2 Business Logic | 通过 Fake Store / Fake Cache / Fake EventBus 执行业务用例；内存状态流转 | SQL、SQLite、文件系统、真实 HTTP/Redis |
| L3 Store / Infrastructure | SQLite in-memory、SQLite tempfile、MySQL、PostgreSQL、Redis、RabbitMQ、文件系统 adapter、迁移和 SQL contract | 只为验证业务分支而重复搭建整套服务 |
| L4 Integration | 多 adapter / API + Application / 事务边界 / outbox + consumer 协作 | 已由 L1/L2 覆盖的全部业务分支重复验证 |
| L5 E2E | 真实部署组合、关键跨服务用户旅程 | 每次快速 CI 全量运行 |

## 3. 当前依赖审计

### 3.1 数据库与持久化

| 模块 | 当前抽象/实现 | 判断与建议 |
|---|---|---|
| `libs/common-db` | `DbPool`、SQLx 多方言、SQLite test-kit | 连接池/方言基础设施，不是领域 Store；保留 L3 |
| `libs/common-cache` | `Cache` trait、`MemoryCache`、Redis adapter | 已具备良好抽象；扩充 contract tests，不重复造 Cache trait |
| `libs/common-event` | Event/Outbox repo traits 与 SQL 实现 | 已有边界；业务状态机可 Fake，outbox SQL/事务仍需 L3 |
| `services/token-service` | 多处直接使用 SQLx/DbPool；测试资产集中在 grant、bootstrap、refresh、key 等 | **最高优先候选**：先识别业务决策与 SQL 编排边界，再为 grant/bootstrap 等高收益子域抽小型 Store trait |
| `services/iam-service` | 用户、角色、权限、租户、membership 等 DB 驱动流程 | **高优先候选**：permission/membership/tenant 规则可 Fake 化；唯一约束、隔离和事务留在 L3 |
| `services/notification-service` | recipient、announcement、membership projection、consumer/outbox | 先复用 Event/Outbox trait；recipient 解析与受众规则优先 L2 |
| `services/file-service` | 已有 `ObjectStore` / LocalStorage 方向 | 业务元数据规则与对象存储 adapter 分离；LocalStorage 真实 I/O 归 L3 |
| `services/api-gateway` | Redis blacklist 已抽到 common-cache TokenBlacklistService | 复用既有 Cache abstraction；Redis TTL/连接/网络保留 L3 |
| `services/audit-service` | SQL persistence + 模型/风险逻辑 | 风险判定和事件映射可 L1/L2；写入/查询/事务留 L3 |
| `services/prue_backend` | SQLite 内存测试样板 | 作为 SQLite L3 样板；不要将 SQLite 测试称作纯业务逻辑 |

**不建议**给每个表或实体机械创建 Repository。Store trait 应围绕业务用例所需的最小操作定义，避免把 SQL CRUD 逐字映射成一套庞大通用接口。

### 3.2 SQLite 的准确定位

当前白名单中可见以下需要重新归层的资产：

- `digua_common_db` 的 `query_macro_test` 使用 `sqlite::memory:`，并含 PostgreSQL env-gated 测试分支。
- `sqlite_fixture_test` 与 `test_kit/sqlite_fixture.rs` 验证 SQLite fixture/fixture 生命周期。
- `prue_backend` 的 `menu_config_model_test` / `menu_config_service_test` 使用 SQLite 内存数据库。
- `file_service::local_storage_test` 验证文件系统行为，使用临时目录。

这些测试可以不启动 Docker 或数据库服务，但仍执行真实 SQLite/文件系统行为，故应归 L3，而不是 L1/L2。SQLite 是测试适配器，不可作为 MySQL/PostgreSQL SQL 行为的替代证明。

### 3.3 外部依赖

| 依赖 | 当前替身/入口 | 现状与改造建议 |
|---|---|---|
| 文件系统 | tempfile / LocalStorage | 业务逻辑改用 ObjectStore Fake；路径、安全、原子写、权限、清理由 L3 验证 |
| Redis | Cache / MemoryCache / SharedRedisCache | 已有抽象；Redis TTL、序列化、连接复用、故障语义保留真实 Redis 测试 |
| HTTP | wiremock、reqwest、ResilientClient | L2 可验证调用决策/请求契约；少量 L3 验证真实 client timeout/TLS/连接行为 |
| 消息队列 | RabbitMQ testcontainers、Event/Outbox traits | 业务事件处理用 Fake；确认/重投/ack/nack、死信、连接断开保留真实 RabbitMQ |
| 系统时钟 | 部分业务服务已有注入时钟；其他代码可能直接用 chrono::Utc::now | 对过期、限流、租约、重试等时间敏感规则，按模块注入 Clock；避免全仓一次性替换 |
| 随机数/ID | UUID/Rand 直接调用与测试固定值并存 | 仅在可重复性/幂等规则需要时注入 IdGenerator/RandomSource，不做无收益抽象 |
| 后台任务 | Tokio task / interval | 业务决策与调度触发分离；调度器 adapter 单测可手动 tick，少量真实 runtime 集成测试 |
| Event Bus | Event/Outbox repo traits | 内存 Fake 验证业务事件；数据库 outbox 与 broker 投递一致性留 L3/L4 |
| Consul | wiremock registration 测试与真实服务注册路径 | 请求构造可 L2；真实注册/续约/故障恢复若为发布关键路径则 L4 |
| Docker/Testcontainers | MySQL/Redis/RabbitMQ fixtures | 限定 L3/L4；不应由 L1/L2 job 间接触发 |

## 4. 测试分类清单（按现有主要测试资产）

以下为审计分类，不是对每一个测试函数的逐条断言。后续实施 WP 必须把分类落到测试文件/目标，并保持新增文件自动归类。

| Package / 测试资产 | 当前主要测试内容 | 建议分类 |
|---|---|---|
| libs/authz | permission probe、JWT audience/permission | L1/L2 |
| libs/common | password / common helpers | L1 |
| libs/common-cache | Cache、TieredCache、Blacklist Fake、Redis adapter | L1/L2 + L3 Redis |
| libs/common-config | config/provider、wiremock HTTP | L1/L2 |
| libs/common-consul | wiremock 注册契约 | L2；真实 Consul 才是 L3/L4 |
| libs/common-crypto | 加解密、签名 | L1/L3（真实 KMS 如存在） |
| libs/common-db | SQL render、SQLite、MySQL/PG、migration | L3 |
| libs/common-error | error response contract | L1 |
| libs/common-event | event model、outbox SQL、Rabbit/Redis | L1/L2 + L3/L4 |
| libs/common-health | health model/handler | L1/L2 |
| libs/common-http | retry/resilience/streaming + loopback | L1/L2 + 少量 L3 |
| libs/common-jwt / jwt-ctx | token/cache/principal/extractor | L1/L2 |
| libs/common-log | log/audit event formatting | L1/L2 |
| libs/common-ratelimit | pure rate limit rules | L1；Redis-backed limiter 需 L2/L3 补齐 |
| libs/common-telemetry(-axum) | trace context / middleware | L1/L2 |
| libs/common-validator | validation rules | L1 |
| services/api-gateway | Router/middleware/JWT/rate-limit/blacklist | L2 + Redis L3 |
| services/audit-service | models、risk、PG roundtrip | L1/L2 + L3 |
| services/file-service | error/model/query/upload/local storage/tenant isolation/PG | L1/L2 + L3 |
| services/iam-service | password、users、roles、permission、tenant、bootstrap、PG | L2 + MySQL/PG L3/L4 |
| services/notification-service | recipient、announcement、consumer、membership、PG | L2 + MySQL/Redis L3/L4 |
| services/prue_backend | model/service + SQLite + PG | L1/L2 + SQLite/PG L3 |
| services/token-service | issuer、OAuth/grant、bootstrap、refresh、keystore、MySQL/PG | L2 + MySQL/PG L3/L4 |
| services/iam-outbox-publisher | publisher/worker 组合 | L4；纯调度/映射可拆 L1/L2 |
| SDK Rust/Java/TS | serialization、HTTP client、error classification、cache | L1/L2 + adapter L3 |
| packages/cli、scripts | CLI parsing、spawn、Docker build、migration checks | L1/L2 + 进程/文件/DB L3 |
| tests/e2e | 真实 API 用户旅程 | L5 |
| tests/load | 吞吐/延迟/容量 | 性能测试，单独运行 |

## 5. 改造映射表

| 现有测试/模块 | 当前方式 | 建议方式 | 预期收益 | 风险 |
|---|---|---|---|---|
| `token-service` grant/bootstrap 业务分支 | 多个 MySQL 集成测试承载业务规则与 SQL 结果 | 抽最小 Grant/Bootstrap Store port；业务规则移 L2 Fake；SQL 原子性保留 L3 | 高：减少重复启动 DB、迁移与 seed | 中高：唯一约束/事务/锁语义不能被 Fake 掩盖 |
| `iam-service` permission/membership/tenant | MySQL 测试中混合业务决策和 DB 状态 | 小型 Permission/Membership Store；规则 L2，隔离/约束/事务 L3 | 高 | 高：租户边界与授权语义敏感 |
| `notification-service` recipient resolver | 部分已有纯逻辑/wiremock，另有 DB-backed flow | 先完善 Resolver 输入输出模型和 Fake repo；仅将数据选择规则移 L2 | 中高 | 中：投影新鲜度/一致性不能 Fake 证明 |
| `file-service` LocalStorage | 临时目录 + 真实文件 I/O | 业务元数据与 ObjectStore Fake 分离；路径、权限、原子性留 L3 | 中 | 中：安全路径和清理语义 |
| `common-event` outbox/consumer | SQL outbox + RabbitMQ 集成混合 | Fake EventRepo 测业务决策；SQL transaction + broker delivery 留 L3/L4 | 高 | 高：至少一次投递、幂等、ack 顺序 |
| `common-db` SQLite tests | SQLite memory/tempfile 混在逻辑测试入口 | 独立 Store L3 job/命令；按需测试 migration/CRUD | 中（逻辑 job 变快、边界清晰） | 低中：必须保留原测试 |
| `api-gateway` blacklist | Cache trait + MemoryCache 已覆盖业务语义，Redis adapter 有真实测试 | 维持现状；补齐 contract suite 和故障语义分层 | 已获得收益，后续低 | 中：fail-open 策略须保留决策记录 |
| `common-ratelimit` | 纯规则与 Redis 限流行为尚未形成完整双层验证 | 抽规则纯函数/时钟输入，Redis adapter contract 保留 | 中 | 中高：窗口边界、原子 incr/expire 语义 |
| `scripts/test-logic.js` | PURE/MEMORY/SQLITE 单一白名单 | 拆 L1/L2 strict allowlist 与 L3 SQLite/adapter allowlist；分类检查改为强制失败 | 高：防止逻辑测试悄悄重新依赖 I/O | 低 |
| `dialect-matrix.yml` | 多 job 重复编译和固定准备步骤 | 复用缓存策略、合理 matrix 分组、避免无必要的重复 package tests | 中高 | 中：不同方言 feature 组合必须保留 |
| 多个 workflow | push/PR 重叠触发，无统一 concurrency 约束 | workflow concurrency group 按 workflow + ref，PR 更新 cancel-in-progress；main 保留最新 commit | 高：减少过时 CI 占 Runner | 低中：不可取消 release/发布流程 |
| `core-crates.yml` | common-error 独立测试 | 核实与 workspace logic/public-release 的重叠后决定合并或保留单独快速门禁 | 低中 | 低 |
| E2E | 完整环境 API 全量 | 保留 smoke 与 release/full E2E 两档，按变更范围/发布门禁触发 | Runner 节省明显 | 中：不能削弱发布覆盖 |

## 6. 性能基线与证据

> **验收状态：部分完成。** 本轮已整理仓库内可追溯的历史实测与缺失指标，但没有在审计 commit 上运行全仓 test discovery，也没有完成三次暖缓存重复计时。因此本节是“现有证据盘点”，不是完整的改造前性能基线。完整基线是 WP-0 的首要交付，完成前不得开始宣称某个改造带来全仓百分比提速。

### 6.1 已有可追溯实测

| 项 | 已知实测 | 来源/限制 |
|---|---:|---|
| `cargo test --workspace --lib -j 4` | 228 passed / 0 failed | WP-TEST-01 2026-11-26 设计记录，SHA `28b3a0c8`；未记录总耗时 |
| token-service keystore 39 个用例 | 102.8s → 7.5s | 2026-11-29 profile 优化记录；只优化 `num-bigint-dig` |
| 单次 RSA-2048 keygen | 0.9–3.1s → 38–181ms | 同上，测试构建只对单一依赖开 opt-level 3 |
| token-service lib tests（94 用例） | 64.10s / 106.93s → 7.44s | GitHub CI 2 核 runner，profile 优化前后 |
| token-service 整包 | 209–232s → 103s | 同一记录；含编译与各测试 target |
| `test-services-postgres` | 约 9m14s / 9m25s → 7m14s | 2026-11-29 记录；当时仍为串行包执行，后来拆为 3 组并行 |
| PG 服务测试分组关键路径 | 约 3m20s | Dialect Matrix 设计注释记录的实测：iam 3m20s、token 2m44s、rest 3m10s（含固定准备） |
| E2E smoke / full | 文档估计约 2 min / 5 min | `docs-site/guides/testing.md` 的历史说明，不是本次重新测量 |

### 6.2 本次未获得的基线

| 指标 | 状态 | 后续测量方法 |
|---|---|---|
| 全仓测试函数总数 | 未测 | 用 cargo nextest list / Rust AST + Vitest/Jest/Java test discovery 汇总 |
| 每个 package 的总用例数 | 未测（除上述历史样本） | 在固定 commit、固定 runner、暖缓存条件下采集 |
| 当前 L1/L2 总耗时 | 未测 | 记录 test:logic 各阶段与各 package wall time |
| SQLite Store 总耗时 | 未测 | 独立 L3 SQLite job 输出 JUnit/JSON timings |
| MySQL/PG/Redis/RabbitMQ 各层耗时 | 部分有历史 job 数据 | 为每个 job 统一上传 timing artifact |
| 数据库初始化/迁移次数 | 未测 | fixture wrapper 计数/结构化日志 |
| 文件 I/O 测试数量 | 未测 | 逐测试目标分类 + adapter fixture instrumentation |
| Docker/Testcontainers 使用次数 | 未测 | 静态扫描 `testcontainers` 与 fixture 调用 + 运行时记录 |
| Windows CI 耗时 | 未见仓库级可比数据 | 若项目实际支持 Windows runner，单独加非阻断基准；不影响 Linux 主门禁 |
| Linux CI 耗时 | 有局部历史记录，缺统一分层基线 | 同 SHA、同 runner、暖缓存重复至少 3 次取中位数 |

不得将用户此前其他仓库的 Infrastructure.Tests Windows 357s 数据套用到 LMMS。本报告只使用 LMMS 仓库证据。

## 7. CI 现状与问题

### 7.1 GitHub Actions

当前可见 workflow：

- `logic-tests.yml`：无服务容器，执行 `scripts/test-logic.js`。
- `dialect-matrix.yml`：SQLite、MySQL、PostgreSQL、服务 MySQL、服务 PostgreSQL 三组矩阵；服务 PG 分为 iam/token/rest 三路。
- `core-crates.yml`：单独执行 `digua_common_error --lib`。
- `public-release.yml`：发布/公共 API 校验与更完整构建检查。
- `openapi-generation-validation.yml`：OpenAPI 生成校验。
- Java SDK 发布和 Java 8 示例集成 workflow。

逻辑测试与 Core Crates 的测试范围存在重叠；Dialect Matrix 的 MySQL/PG job 本身也覆盖大量服务 tests。是否进一步合并，应以 job 依赖图和真实运行时长为依据，不宜仅因名称不同就删除。

### 7.2 近期 CI 重复触发

2026-12-01 审计时，Actions API 返回 12 个 queued/in_progress runs，覆盖多个旧 FIX 分支与 main 多次 push。已关闭三个仅用于 CI 的 draft PR：#40、#42、#44，当前没有 open PR。

**限制**：当前 GitHub 连接只暴露 Actions GET 查询，不提供 workflow run cancel 写操作。因此无法通过本次连接取消已排队/运行中的 run；关闭 PR 只能阻止相关 PR 继续作为开放变更触发后续流程，不能保证取消已存在的 run。审计时仍有 main push 和历史分支 runs 活动。不要将其描述为“全部 CI 已终止”。

### 7.3 推荐 CI 目标

1. L1/L2 fast lane：无数据库、无 Docker、无文件持久 I/O；每个 PR 必跑。
2. L3 Store lane：SQLite + MySQL/PG/Redis/Rabbit adapter contract；PR 按受影响模块或 nightly 执行完整矩阵。
3. L4 Integration：关键跨组件事务/outbox/API 流程；PR 必要子集 + nightly 全量。
4. L5 E2E：关键 smoke 按需；完整 E2E 发布前或定时。
5. 为每个 workflow/ref 增加 concurrency group，PR 更新时取消过时运行；main 分支只保留最新 SHA 的重复性验证。
6. 使用一次 checkout/toolchain/cache 准备尽可能运行多个轻量逻辑 job；避免多个 job 在相同 commit 上重复编译完全相同依赖图。
7. 不通过跳过测试、降低断言或关闭数据库约束来节省时间。

## 8. 明确回答验收问题

### 8.1 哪些测试能够完全脱离数据库？

- Rust 纯函数与领域模型单测。
- Fake Store/Cache/EventRepo 驱动的业务规则和状态流转。
- oneshot Router 测试（若 state 完全由 Fake 提供）。
- wiremock 模拟外部 HTTP 协议的业务调用测试。
- JWT、权限、错误映射、配置解析、限流决策（将时间作为输入）等纯规则。

### 8.2 哪些测试必须保留真实 SQL？

- CRUD/query mapping、NULL/JSON/序列化和排序分页。
- 唯一约束、外键、索引与数据库错误映射。
- 事务原子性、并发写、行锁、隔离级别、死锁与 lock wait。
- migration/bootstrap/rollback 与 schema compatibility。
- MySQL/PostgreSQL 方言差异和真实 SQL 执行。
- outbox 与业务数据同事务提交。
- SQLite adapter 自身行为（若 SQLite 是产品支持方言）。

### 8.3 哪些模块最值得先改造？

1. Token service：grant/bootstrap/refresh 业务规则与 SQL 混合明显，测试数量/耗时高。
2. IAM service：permission/membership/tenant 业务逻辑适合 Fake，但必须保持真实租户隔离测试。
3. Notification service：recipient/announcement 规则可与持久化和消息投递分离。
4. Common rate limit：纯规则与 Redis 原子操作需要明确分层。
5. File service：元数据业务逻辑与文件系统 adapter 分离。

### 8.4 最大收益来自哪里？

- 将重复跑在 MySQL/PG 上的纯业务分支迁到 L2 Fake，不再每条用例重建 schema。
- 减少每个测试 target 重复启动容器/建库/执行 migrations。
- 让 SQLite 和文件系统测试从 L1/L2 移到独立 L3，缩短逻辑快车道。
- CI 使用 concurrency 去掉过时 runs，减少重复构建。
- 已验证的 RSA test-profile 优化继续保留；不要再盲目提高全局 opt-level。

### 8.5 是否有架构性问题需要先解决？

**有，但范围应受控**：

- 业务服务直接持有 DbPool/SQL 的耦合使业务逻辑测试必须构造 DB state。
- Store contract 尚未成为统一可复用的测试资产。
- 当前 test:logic 把 SQLite/文件系统混入 no-infra 逻辑测试。
- 测试分类白名单只对一部分 Rust integration-test 文件做扫描，新增 `src` 单测、SDK 测试和 E2E 分类缺少统一治理。
- CI 缺少全 workflow concurrency 和统一 timing artifact。

先修正分类/CI 基础，再以 Token/IAM 等业务域做纵向切片，不需要先进行全仓基础设施重写。

## 9. 独立复审与已知限制

本报告经过一次独立于初稿撰写过程的交叉检查，复审结论如下：

1. **范围覆盖**：已检查 Rust workspace、主要 service/library 测试目录、逻辑测试脚本、GitHub Actions workflow、E2E/load 资产及仓库中的历史测试设计记录；本轮采用静态仓库审查，不是完整执行环境审计。
2. **分类粒度**：第 4 节是 package/主要测试资产级分类，不是逐个 test function 或逐个 test target 的最终清单。WP-0 必须把分类落实到真实 test target，并对新增目标 fail-closed。
3. **数量口径**：137 个 Rust integration-test 源文件、231 个广义 test-like 文件均是文件数量，不是测试用例数。Cargo package 数是 manifest 数口径，不应替代 test project 数。
4. **性能证据**：历史数据只用于定位优先级，不构成当前 main 的可比基线；全仓各层 wall time、Windows/Linux 对照、DB 初始化与 migration 次数仍未测。
5. **CI 状态**：审计时有 12 个活动/排队 run；后续复查时活动 run 已归零。当前没有 PR，因此复查时未因本审计变更新增 CI。此前缺少取消写权限的说明仍然有效，但当前不应再称有活动 CI。
6. **实施边界**：本阶段没有改动业务代码、测试实现或 CI 配置。Store trait 仅作为候选设计方向，必须先通过 WP-2 contract harness 验证，不预设每个服务都需要新增 Repository。

**独立复审结论：** 文档可提交独立设计评审；但 WP-LMMS-TEST-ARCHITECTURE-01 的完整验收仍未完成，必须先执行 WP-0 的实测基线工作。建议评审通过后，实施顺序仍从 WP-0 开始，而不是直接改造 Token/IAM 生产代码。
