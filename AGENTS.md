# coder-micro-services AI 协作指南

> 深度上下文（服务地图、架构、完整 pitfall 列表、ADR 索引）见 [`docs-site/ai-context.md`](docs-site/ai-context.md) — 接手本仓库时**先读它**。
> 端到端开发流程与 push 前门禁见 [`docs-site/developer-workflow.md`](docs-site/developer-workflow.md)。本文件只收最高频、最易踩坑的要点。

## 语言偏好

AI 的**思考过程、文档撰写、对话回复必须使用中文**。代码注释、commit message、技术术语保持英文。

## 回复风格

你是高效助手。规则：

1. 只回答必要信息，不寒暄、不重复问题。
2. 默认用要点/表格/代码，不写长段落。
3. 不确定先问1个关键问题；信息够就直接做。
4. 输出不超过我要求的字数/条数；未指定则尽量≤200字。
5. 不复述上下文，不解释显而易见的内容。

## 开发环境

- **日常开发：编译 + 测试在主机上跑**（不进 Docker 编译容器，增量编译复用宿主 target 目录）：
  ```bash
  node scripts/build-cargo.js --debug                   # 全部 service，debug
  node scripts/build-cargo.js --debug token-service    # 单个 service
  node scripts/build-cargo.js                          # 全部 service，release
  node scripts/build-cargo.js --no-prune ...           # 跳过编译后 target/ 剪枝
  ```
  - **自动只保留最后一次编译产物**（2026-12-03 起，`scripts/lib/target-prune.js`）：`build-cargo.js` 全部编译通过后自动清理 `target/` 中旧哈希、旧 `incremental/`、旧顶层产物与其他 profile 目录（基于 Cargo JSON 输出流，兼容 Cargo 1.100+ 新布局与旧布局，失败自动跳过以保留缓存；`--no-prune` 可关闭）。
  **2026-11-09 起统一走 host 本机 cargo，不再走 WSL2 发行版**：
  - Windows：host 原生 MSVC 工具链。`scripts/lib/host-runner.js` 自动定位
    Visual Studio 的 `vcvars64.bat` 并注入 `INCLUDE` / `LIB` / `PATH`——否则
    `ring` / `aws-lc-sys` 的 C 依赖会在 build script 阶段报 `D8050 无法加载 c1.dll`
    / `C1083 stddef.h`。装了 VS 2022 / VS 18 任一版本的 Build Tools 即可，脚本自动发现。
  - Linux / macOS：host 原生 gcc/clang，直接本机 cargo。
  - 测试直接连 Docker 里的共享中间件：MySQL 单元默认 `127.0.0.1:33306`、Redis `127.0.0.1:36379`（`infra-mysql/.env`）；PG 单元导出 `127.0.0.1:5434`（`infra-postgres` dev overlay）。
  - 设计细节见 `docs/superpowers/specs/2026-10-27-host-native-build-test-design.md`。
- **集成测试（含 MySQL / testcontainers）**：本机起好中间件（`pnpm run dev:infra:mysql` 或 `dev:infra:pg`）后直接 `cargo test -p <svc>`；CI 当前被 `LMMS_CI_ENABLED` 门暂停（2026-11-07 起），需要时在 GitLab 手动 Run pipeline 并传 `LMMS_CI_ENABLED=true`。
  发布镜像（多架构 / musl）只能走 `node packages/cli/bin/coder.js build images`，主机侧产物与之不等价。
- **纯单元测试可以脱离容器跑**（前提：本机有 MSVC Build Tools / cc / gcc）：
  ```bash
  # 单 service 的纯单测（src/ 下的 #[test] / #[tokio::test]），不依赖 MySQL
  cargo test -p token_service --lib
  ```
  两个常见坑：
  - `utoipa-swagger-ui` 已切 `vendored` feature（2026-11-30，WP-LMMS-SERVICE-AUTH-FIX1）：zip 由 `utoipa-swagger-ui-vendored` crate 内嵌提供（同为 swagger-ui 5.17.14），build.rs 走离线分支——**裸 `cargo` 任何机器 / CI / bind-mount 容器都不再需要 `SWAGGER_UI_DOWNLOAD_URL`**（`scripts/build-cargo.js` 的自动注入保留，显式 env 优先）。`infrastructure/vendor/` 的 zip 保留作离线兜底（可手动 `SWAGGER_UI_DOWNLOAD_URL=file://...` 引用）。
  - 不要 `sudo chown` repo 根目录的 `target/`——会被 docker volume `coder-cargo-target` 抢回去。用 `CARGO_TARGET_DIR` 指向用户-writable 目录。
- crates.io 已在 `.cargo/config.toml` 替换为 `rsproxy.cn` 镜像；CI 走内网 `crates.kudi.repos`。
- 起本地开发：`pnpm run dev:infra:pg`（或 `dev:infra:mysql`，Consul/Redis/RabbitMQ/DB）→ 各服务 `cargo run`。`pnpm run check:env` 检查环境。

## Git 与提交规范

- **任务分支优先**：新阶段功能 / 验证工作从 `main` 新建描述性分支（如 `validation/software-project-management`、`feat/<scope>`）；**一个任务一个 commit**；**禁止 amend / force-push**。
- Commit message：`<Phase>:<summary>` 或 `feat(scope): <summary>`（如 `docs(plan): ...`、`fix: ...`）。
- **改代码前先有 spec**：`docs/superpowers/specs/YYYY-MM-DD-<topic>-design.md`，同提交周期内创建。

## CI 门禁（push 前必须全过）

```bash
node scripts/check-service-standard.js      # 服务规范（services/**）
node scripts/check-spec.js                  # OpenAPI / 错误码 / 权限码（services/**/openapi.yaml）
node scripts/contracts-gen.js --check       # 契约漂移（contracts/**）
node scripts/check-db-naming.js             # 表名服务前缀（migrations + sqlx 查询）
node scripts/dump-openapi-specs.js && git diff --exit-code -- 'services/*/openapi.yaml'
```

GitLab CI `test` 阶段跑其中部分门禁（service-standard / spec / contracts / openapi-drift / image-env）+ `cargo test --workspace --lib` + E2E；**当前 pipeline 全局被 `LMMS_CI_ENABLED` 门暂停**，push / MR / tag 均不触发。也可装 pre-commit（`.pre-commit-config.yaml`）本地拦截。

## 契约层与代码生成

`contracts/` 是前后端单一真相源：`error-codes.yaml` / `permissions.yaml` / `events.yaml` / `http-conventions.md` / `db-conventions.md`。

- 改 YAML 后跑 `node scripts/contracts-gen.js` 重新生成 5 路产物：`libs/common-error/src/codes.rs`、`libs/authz/src/perms.rs`、`libs/common-event/src/{routing_keys,events}.rs`、`packages/contracts/src/{error-codes,permissions}.ts`、`packages/cli/lib/tool-codes.js`。**禁止手改这些生成文件**。
- **表名必须带服务前缀**（共享库 + tenant_id 隔离，PG/MySQL 双方言）：`iam_` / `audit_` / `token_` / `ntf_` / `file_`。规则见 `contracts/db-conventions.md`，违例由 `check-db-naming.js` 拦截。

## 前端集成

**框架不随附前端控制台**（PRISM console 已于 2026-10 从本仓库移除）。前端项目位于各自业务仓，通过以下方式接入 api-gateway（唯一公共入口，host port 3000）：

- **TypeScript / 浏览器**：仓库顶层 `packages/@idevance/contracts`（错误码 / 权限码 / OpenAPI 客户端 TS 产物）、`packages/@idevance/http`（框架无关 HTTP 客户端，token 注入 / 单飞刷新 / 错误码转文案），以及 `sdk/<svc>-services` 四个微服务 SDK（`config-services` 于 2026-11-06、`prue-services` 于 2026-12-02 随对应服务移除）：`iam-services`（登录/用户管理/token 管理）、`audit-services`（日志/合规导出/保留策略）、`file-services`（multipart 上传/下载/预签名）、`notification-services`（公告/未读数，不含 WS）——npm TS 包放 `sdk/` 系**位置例外**（用户裁决 2026-10-31）。CI `packages_test` job 守门。
- **服务端 SDK**：`sdk/java`（Maven）、`sdk/rust`（kellnr）；C# SDK（`sdk/dotnet`）规划中，尚未创建。

## OpenAPI（auto-generated）

`services/*/openapi.yaml` 由 utoipa 从代码生成，**禁止直接编辑**。改路由后：编辑 `#[utoipa::path]` 注解与 `src/openapi.rs` → 跑 `node scripts/dump-openapi-specs.js` 重新生成 → commit。CI 用 `git diff --exit-code` 检测漂移。

> utoipa 若要调 `to_yaml()`，服务 `Cargo.toml` 必须带 `features = [..., "yaml"]`，否则编译失败。

## 数据库迁移

- **默认 forward-only**：不编辑已发布迁移，新增 `V{N+1}__*.sql`；门禁 `pnpm run check:gates`（check-db-naming + check-pg-migrations）。
- 每个有 DB 的服务同时维护 `migrations/mysql/` 与 `migrations/postgres/` 两套。
- 项目处于开发阶段、**无生产数据**：可大胆重构、删废弃代码，无需向后兼容；大规模重构时可整体重建迁移集（无数据需保留）。

## 工程原则：低并发优先、事务原子性与实现简单

**系统并发假设**：LMMS 面向的系统并发量不高，正常情况下不会出现大量用户同时执行相同业务操作。设计业务功能以低并发为默认假设：

- 优先保证业务逻辑正确、数据一致和代码可维护。
- 不应仅因为理论上存在并发可能，就引入复杂的并发控制架构。
- 不默认把多实例同时执行、极端并发竞争、分布式竞争当作每个功能必须解决的问题。
- 不为尚未出现、没有实际业务依据的并发风险显著增加系统复杂度。

**数据库事务原则**（单库内可完成的业务操作）：

- 优先使用普通数据库事务，一个业务操作尽可能全部成功或全部失败；出错回滚，不留部分成功的数据。
- 尽量缩短事务时间；**事务中不调用外部 HTTP 服务或其他微服务**。
- 不为理论上的并发安全把简单业务拆成复杂的多阶段状态机。
- 标准形态：`BEGIN → 执行业务操作 → 验证结果 → COMMIT`；出错：`ROLLBACK → 返回错误`。
- COMMIT 结果不明确时**不得假定成功或失败**——重新查询实际业务状态确认。

**并发控制原则**——默认**不引入**：分布式锁、数据库租约/续期、Fencing Token、多阶段并发仲裁、延时队列/候选者选举、应用层 Atomic 状态机、专用 Watchdog 事务监督、为理论极端并发设计的复杂 CAS 状态转换、应用层强制终止数据库事务的机制。普通数据库事务、必要的主键/唯一约束仍然使用；若简单的约束+事务足以保证正确，就不再叠加并发控制层。

**跨服务操作**：多个微服务之间不假设存在共同数据库事务。优先采用简单明确的顺序执行：①执行本服务业务 → ②调用下一服务 → ③确认结果 → ④保存业务进度；中途失败按业务需要明确重试、补偿或人工恢复。不为理论上的跨服务原子性默认引入 Saga / 分布式事务协调器 / 通用工作流引擎——业务确实需要时才考虑。

**唯一约束与数据完整性**（低并发 ≠ 降低数据正确性）：主键/外键维护必要数据关系；业务唯一数据设唯一约束；关键状态做合法性检查；避免重复创建同一业务对象；失败后能明确判断业务是否完成。这些是基本数据正确性要求，不属于过度并发设计。

**复杂度引入门槛**——只有满足以下之一才考虑复杂并发控制：已有真实业务场景证明普通事务+约束不足；出现可复现的数据竞争/损坏；有明确的并发量、性能或可靠性指标；有必须支持多实例同时执行的产品需求。引入前必须说明：①要解决的具体问题；②普通数据库事务为何不能解决；③复杂机制的收益；④新增的维护成本与故障模式。没有充分证据就不引入。

> 实例：Bootstrap 首初始化曾按多实例并发仲裁实现（候选窗口/执行权租约/Fencing/Watchdog/KILL 终止），2026-11-29 SIMPLIFY 重构移除，回归顺序执行 + 逐步持久化 + 显式恢复（`docs/bootstrap-deploy.md`）。

## 身份认证

- **禁止使用 `X-User-*` headers**；下游服务从 `Authorization: Bearer <jwt>` 解码 payload（不验签，信任网关已验签）。
- 用 `libs/jwt-ctx::Principal` extractor 取身份。网关负责 RSA 验签 + exp 检查，Authorization 原样透传；注销/权限变更失效由 Redis 黑名单 + perm_epoch 兜底（详见 `services/api-gateway/AGENTS.md`）。

## 服务规范

每个 `services/<svc>/` 下有 `AGENTS.md` 声明本服务约定（端口、DB、端点域、env、豁免项）— **改该服务前先读**。8-item 规范覆盖 Dockerfile / Swagger / 健康检查 / 迁移 / README / tests 等。关键 env：`SWAGGER_ENABLED`、`HEALTH_CHECK_REQUIRED`、`MIGRATIONS_REQUIRED`。

> 跨服务审计写不再走直连 HTTP，走 RabbitMQ + transactional outbox（`idevance_common_event::SqlOutboxRepo::enqueue`，同事务入队）。详见 `docs-site/ai-context.md` §3.4。

## Skill 目录

Skill 分**下游(downstream)** 与 **仓库 repo-local / 平台**两类，全部在 `.agents/skills/`。

### ① 下游（downstream）——供下游创建/维护 Java & Rust 业务微服务

| 意图 | Skill（仓库 `.agents/skills/…`） | 备注 / 常用命令 |
| --- | --- | --- |
| 新建 Rust 服务 | `coder-new-service` | 8-item 服务标准 |
| 加路由 | `coder-add-route` | 改完跑 `node scripts/dump-openapi-specs.js` |
| 加迁移 | `coder-migrate-db` | 多方言语义迁移（mysql + postgres） |
| 新建 Java 服务 | `coder-new-java-service` | Spring Boot 3 + JDK 21 |
| 加路由 | `coder-add-java-route` | 加 Controller/DTO |
| 加迁移 | `coder-migrate-java-db` | Java Flyway 迁移 |

### ② 仓库 repo-local / 平台（本仓开发用）

| 意图 | Skill | 常用命令 |
| --- | --- | --- |
| CI 红标诊断 | `.agents/skills/coder-ci-diagnose` | — |
| 跨服务事件链路 | `.agents/skills/coder-contract-trace` | — |
| 迁移回滚 | `.agents/skills/coder-migration-rollback` | 紧急 forward-only 回滚 |
| OpenAPI/契约校验 | `.agents/skills/coder-openapi-contracts-sync` | 改路由后跑 5 门禁 |
| 纯/Rust 单测 | `.agents/skills/coder-rust-unit-test` | — |
| 性能剖析 | `.agents/skills/coder-perf-profile` | — |
| 审查 PR | `.agents/skills/coder-microservice-review-checklist` | — |
| 通用编码守则 | `.agents/skills/karpathy-guidelines` | — |
| **PRISM 设计约束** | `.agents/skills/prism-design` | 写任何前端 UI 前必读（前端在业务仓，框架不随附） |
| **新业务系统前端** | `.agents/skills/scaffold` | 拷贝壳 + 装基础包 + 品牌化（业务仓前端，经 `packages/*` 接入网关） |
| **壳升级同步** | `.agents/skills/update-shell` | 上游壳 diff 同步到下游 |
| **生成业务页面** | `.agents/skills/gen-page` | 列表页 + 弹框编辑页 |
| 审查计划 | `.agents/skills/plan-eng-review` | — |

## 网络规则

- 从 GitHub 拉文件（releases / archives / raw）必须走代理：`https://gh-proxy.org/<原始链接>`。
- 内网镜像仓库 `zhcoder-docker-registry.com:8000`。

## 跨仓库分发（包更新模型）

本仓库是**多个下游消费仓的上游**。代表下游：`project-manager` 等业务垂直集成仓。

**分发模型：发版 = 镜像 + 各种包，更新全部走包升级。** 下游不再做源码级同步。

> 发布政策权威文档：[docs/releases/dual-registry-release.md](docs/releases/dual-registry-release.md)（双 Registry 发布规范：`v*` tag 触发公网 CI 发布；内网目标只在发布机本地脚本发布，永不走 CI。触发规则 / 发布矩阵 / preflight 要求以此文档为准）。

- **镜像**：`harbor.kudi.inter:8000/idevance/<svc>:<ver>`（Harbor，2026-12-19 随内网迁移由 `zhcoder-docker-registry.com:8000/micro-server` 改指），下游改 compose 的 image tag 后 `docker compose pull && up -d`。base/builder 镜像仍从 `zhcoder-docker-registry.com:8000/official|builder` 拉取。
- **Rust**：发布到内部 **Kellnr**（`http://crates.kudi.inter:16444`，即 10.1.1.12，`release.toml [sdk].rust_registry = "kellnr"`）—— 在发布机执行 `pnpm run release:sdk:rust`（凭据 `CARGO_REGISTRIES_KELLNR_TOKEN`）。公开发布（crates.io）不属于当前流程，仅在未来明确的公开 release 任务中另行配置。下游 `cargo update -p <crate>`。
- **Java**：`sdk/java` 发布到内网 Reposilite（`http://10.1.1.12:18181`，URL 与快照路由由 pom `reposilite-publishing` profile 提供，认证在发布机 `~/.m2/settings.xml`）——执行 `pnpm run release:sdk:java`（即 `coder release sdk java`）。Maven Central 公网发布走 `v*` tag 触发 GitHub Actions（见 `sdk/java/README.md`）。下游升 `<dependency>` 版本。
- **npm TS**：发布到内部 npm Registry（`http://10.1.1.12:14873/`，`release.toml [sdk].npm_registry` 与各包 `publishConfig`）—— 在发布机执行 `pnpm run release:sdk:npm`（凭据 `~/.npmrc` 的 authToken）。公开发布（npmjs.org）不属于当前流程，仅在未来明确的公开 release 任务中另行配置。下游 `pnpm up @idevance/contracts @idevance/http` / `pnpm add <svc>-services`。

- **git tag 带 `v`，发布镜像 tag 不带 v**：CI `build_images:tagged` 用 `${CI_COMMIT_TAG#v}` 剥 v 后推送，registry 里实际存在的是 `micro-server/<svc>:1.5.0`（**不是** `:v1.5.0`）。下游 `.env` 的 `IMAGE_TAG` 必须填 no-v 值。
- **部署单元的镜像钉版在 `.image.env`**（2026-11-09）：两个示例单元（`examples/docker-deploy/` services-only、`examples/docker-deploy-full/` 全栈含 infra+observability）的 compose 都只写整名变量 `${IMAGE_*}`，值在各自 `.image.env`（入库，无凭据）。**版本号真相源是根 `Cargo.toml` 的 `[workspace.package].version`**（7 个 `services/*` 用 `version.workspace = true` 继承）；`release.toml` 只放方言/镜像源/SDK 目标。平台镜像段机器生成（两单元逐字一致），基础镜像段（full 独有）手工维护、重生成时保留。发布：`coder release images --push`（读服务版本 → 构建 → 成功后写两个单元的 `.image.env`）；体检：`coder release status`；SDK：`coder release sdk rust|npm|java|all`。详见 `docs/deploy-topologies.md`「镜像引用与版本钉版」。
- `mysql-replica` 已于 2026-11-05 移除（生产数据拓扑归 DB 组，lmms 只带单节点开发/测试库）。

### Cargo `[[bin]] name` → 容器内二进制名的强制映射

`[[bin]] name = "x-y-z"`（kebab-case）在 cargo build 时**强制**把磁盘产物名转为下划线 `x_y_z`（[Cargo Book · Targets > Binaries](https://doc.rust-lang.org/cargo/reference/cargo-targets.html#binaries)）。本仓实例：

```toml
# services/notification-service/Cargo.toml
[[bin]] name = "notification-service"    # ↦ /usr/local/bin/notification_service
[[bin]] name = "ntf-outbox-publisher"     # ↦ /usr/local/bin/ntf_outbox_publisher
```

docker-compose `command:` 字段**必须**用下划线。常见踩坑：把 `ntf-outbox-publisher`(kebab)直接抄进 compose（`["ntf-outbox-publisher"]`），启动时 OCI runtime 在 `$PATH` 中找不到对应名，容器创建失败。


## Central Idevance documentation authority (mandatory)

- `Idevance/dev-ai-om` is the single authoritative home for Idevance project-level product/system architecture, Owner decisions, requirements, plans, cross-repository protocols, security/governance policies, audits and reviews.
- Read and follow the [Documentation Authority and Migration Policy](https://github.com/Idevance/dev-ai-om/blob/main/docs/governance/DOCUMENTATION-AUTHORITY-AND-MIGRATION-POLICY.md) and the [Cross-Repository Documentation Migration Register](https://github.com/Idevance/dev-ai-om/blob/main/docs/governance/CROSS-REPOSITORY-DOCUMENTATION-MIGRATION-REGISTER.md).
- This repository remains authoritative for its source code, migrations/schema-as-coded, tests, CI/runtime evidence, provider-owned machine-readable schemas and local build/test/operation instructions.
- Local project-level architecture, ADRs, policies and protocols are migration sources, not competing authorities. Follow current central documents; when a material conflict or unresolved central gap affects work, stop the affected change and raise it for central resolution.
- Preserve local implementation detail and historical evidence; do not silently rewrite or delete source history. A central Draft/Proposed document does not authorize implementation.


## Cross-repository protocol registry (mandatory)

- Central Idevance protocol registry: https://github.com/Idevance/dev-ai-om/tree/main/protocol
- Before designing, implementing, changing, testing or reviewing communication across repositories, services, processes, agents, Runner, MCP or independently deployed programs, consult the central Protocol Catalog and exact Protocol ID specification.
- This includes HTTP/REST, RPC, events/message buses, webhooks, MCP/tool calls, streaming, CLI/process invocation, file/artifact handoff and agent task handoff.
- Record the Protocol ID and version in the Task/PR/change description. Identify whether this repository is provider, consumer or both.
- If no matching protocol exists, create a Draft from the central protocol template and register it in the catalog before implementing the integration. Mark unknowns TBD; never guess fields, auth semantics, retries, idempotency or lifecycle behavior.
- Every externally observable contract change updates the central detailed protocol record and provider-owned machine-readable schema in the same coordinated change. Notify affected consumers and document compatibility, rollout and rollback.
- Provider owns the semantics of its API/event/resource/command. A protocol record being present does not mean it is Approved or Active.
- Keep local schemas, generated clients and conformance tests in the owning implementation repository, linked to the central Protocol ID. Do not create an unlinked competing contract copy.
- Do not implement against Draft/Proposed protocols unless a Task explicitly authorizes a bounded prototype and labels it non-production.

## 当前阶段优先级：功能优先，基础保障，复杂治理后置

当前阶段的首要目标是尽快、可靠地交付用户需要的产品功能。需求理解、端到端业务闭环、可用性和功能验收优先于提前建设复杂的并发控制或高级安全体系。

### 当前阶段必须做到的基础保障

- **功能正确性优先**：先实现当前任务所需的完整业务路径；避免为了尚未出现的规模、理论风险或未来架构而阻塞功能交付。
- **基础并发与数据完整性**：使用适当的数据库事务、主键/外键/必要唯一约束、合法状态转换和基本冲突处理；避免明显的重复写入、数据覆盖和部分成功。按实际业务复杂度选择最简单有效的方案。
- **基础安全不可省略**：适用时保留身份认证、服务端资源授权、输入校验、凭据/密钥保护和必要的安全日志。多租户业务必须有基本租户隔离；未经授权的跨租户或跨 OwnerScope 读写必须由服务端拒绝，不能依赖前端隐藏或前端传入的 Scope 自证权限。
- **不以 mock 代替真实保障**：测试可以使用 mock 验证前端行为，但涉及服务端授权、租户隔离或数据安全的结论，必须有对应服务端实现或真实集成证据支撑。
- **按风险及时处理**：发现会导致数据损坏、越权访问、凭据泄露或核心功能不可用的现实问题，应在当前阶段修复，不得简单以“留到 2.0”为由放过。

### 明确后置到 2.0 的工作

在没有真实业务需求、可复现问题或明确指标前，不主动引入复杂并发架构和高级安全加固，例如分布式锁/租约/Fencing、多阶段并发仲裁、复杂 CAS 状态机、全面 RLS/复杂 ACL 层级、高强度防御纵深体系，以及为极端并发或假设性威胁增加的大量基础设施。

当真实业务规模、风险或合规要求达到需要时，再将这些事项纳入 2.0 规划，基于证据单独设计和验收。

### 决策边界

本规则是当前阶段的优先级与复杂度控制原则，不是取消基础正确性或安全责任的授权。已批准的产品/架构决策、协议契约、任务验收标准及适用法律/合规要求仍然有效；如其明确要求高于上述基础保障的措施，按其权威要求执行。遇到真实风险或规则冲突时，先明确影响并升级确认，不得擅自降低既有强制要求。
