# BRAND-01: Digua → Idevance 品牌迁移评估与实施方案

- **Status**: Proposed（评估文档，未授权实施；本 PR 仅含本文档）
- **Date**: 2026-12-19
- **Evidence base**: `main@efb2935885b20095201b4fc6bf40a7d2d12961f9`（含 HTTP-01/02 已合并、HTTP-03 评估 PR #84 待批）
- **历史背景（不可改写）**：`ADR-007-rename-to-digua.md` 记录了项目早期向 digua 命名的历史迁移；2026-12-18 的 HTTP-01/02 任务曾以"保留现有 `digua_*` 命名"为不可违反约束（当时 PR #79 的 `idevance_*` 命名迁移提案被关闭未合并）。本 BRAND-01 评估由 Owner 于 2026-12-19 直接派发，代表品牌方向的更新决策；上述历史保持原样，不回溯改写。

## 1. 执行摘要

全仓（大小写不敏感、合并去重）**725 个文件**命中 `digua|kudi` 品牌标识，横跨 24 个 Rust crate 包名、6 个 Java SDK 模块（`io.digua` 包 + `KudiHttpClient` 等）、7 个 `@digua/*` npm 包、167 个 services 源文件的 `use digua_*` 导入、CI/发布脚本、协议生成物与大量文档。

**决定性约束（外部调查证实）**：
1. `digua_*` 系列 crate **已发布到 crates.io**（`digua_http_client` 2 个版本、`digua_file_sdk` 2 个版本等，2026-11-21 起发布，`v*` tag 触发公网发布）；crates.io 上的包名**永久占用**，"改名"在 registry 语义上等于"新名字的新 crate"。
2. **ai-pm（Idevance/ai-pm）正在消费** crates.io/kellnr 分发的 `digua_file_sdk 1.9.0`、`digua_common_jwt 1.9.0`、`digua_common_consul 1.9.0`（tls-native），并直接使用 `FileClient`/`SdkError` 等公开 API（pm-infrastructure/docproc_store.rs、apps/pm-api/files.rs）。
3. **ai-pm-frontend 正在消费** `@digua/http`（32 处）与 `@digua/contracts`（6 处）。
4. 内网分发走 **kellnr 私有 registry + mvn.kudi.repos / npm.kudi.repos 域名**（外部基础设施，代码改不动）。
5. **生态内已有 idevance 先例**：`idevance-sem-sdk`（Idevance/sem，ai-pm 已以 path 依赖引入 `crates/idevance-sem-sdk`）——目标命名方向与既有实践一致。

**推荐方案：方案 C（内部先统一，公共入口保持兼容窗口，在下一 major 版本完成公开命名切换）**，公开切换阶段采用方案 B 的兼容手段（新 `idevance_*` crate + 旧 `digua_*` 薄转发壳 + `#[deprecated]` 类型别名）。理由（§6/§7）：crates.io 包名不可改写 + 已有活跃外部消费者，直接改名（方案 A）会造成不可回收的生态破坏；B/C 的差异只在切换时机——C 把破坏性窗口推迟到协调好的 major 边界，同时让 HTTP-03 等在途工作不受阻。

**HTTP-03 与品牌迁移的顺序（§10 明确结论）**：**先完成 HTTP-03 第二阶段（File SDK 迁移到 `digua_http_client 1.10.0` / `KudiWebClient`），再启动 BRAND-02**。理由：在方案 C + 类型别名策略下，后续 `KudiWebClient → IdevanceWebClient` 的公开重命名通过 `pub type` 别名保持源兼容，File SDK **不需要二次修改**；而若先做 BRAND-02 的公开改名，HTTP-03 将被迫同时面对"迁移逻辑 + 更名后 API"两个变量，评审面扩大。双迁移担忧仅在"无别名的直接改名"下成立。

## 2. 全仓库品牌命中清单（统计）

审计方法：`git grep`（大小写各案 + `-i` 合并），范围 = main 全部 tracked 文件；逐类抽样阅读上下文区分生产/测试/文档/历史。

**大小写分布（文件数，可重叠）**：`digua` 695 · `Kudi` 90 · `kudi` 83 · `KUDI` 5 · `Digua` 3 · `DIGUA` 1；**合并去重合计 725 个文件**。

**按顶层范围分布（文件数）**：

| 范围 | 文件数 | 说明 |
|---|---|---|
| `services/` | 195 | 10 个服务 crate，`use digua_*` 导入（167 个文件）+ 配置/文档 |
| `docs/` | 152 | 历史计划/规格/交付文档（多为 D 类历史记录） |
| `sdk/` | 150 | Rust SDK（6 crate）+ Java SDK（6 模块）+ TS SDK（4 目录）+ dist 产物 |
| `libs/` | 102 | 18 个 `digua_common_*`/`digua_authz`/`digua_jwt_ctx` crate |
| `docs-site/` | 50 | 决策/指南/onboarding（含 4 个中文路径文件） |
| `examples/` | 16 | java8-webapi 示例（`io.digua` 包、`KudiCoderProperties`、`KUDI_GATEWAY_URL`） |
| `.agents/` | 13 | 发布技能/脚本（maven/npm preflight） |
| `artifacts/` | 11 | 历史交付报告（D 类） |
| `packages/` | 9 | `@digua/*` npm 包 + cli 发布脚本 |
| 其他 | ~29 | contracts(3)、scripts(3)、.github(3)、test-case(3)、tests(2)、根文件若干 |

## 3. 命名分类（A–F）

### 3.1 Rust 侧（24 个 crate 包，全部在 Cargo.lock）

| 分类 | 清单 |
|---|---|
| SDK crate（6） | `digua_http_client`（目录 `sdk/rust/digua-http-client`）、`digua_file_sdk`、`digua_iam_sdk`、`digua_token_sdk`、`digua_audit_sdk`、`digua_notification_sdk` |
| libs crate（18） | `digua_common`、`digua_authz`、`digua_common_{cache,config,consul,crypto,db,error,event,health,http,log,ratelimit,telemetry,telemetry_axum,validator,jwt}`、`digua_jwt_ctx` |

Rust 公开 API 品牌（`digua_http_client`）：`KudiWebClient`（client.rs:14）、`KudiHttpError`（error.rs:4）+ 5 个类型别名 `AuthError/ServerError/NetworkError/ValidationError/RateLimitError`（error.rs:75-79）、`KudiHttpOptions`（options.rs:4）；非品牌别名 `SdkError` 已存在（lib.rs:44）。运行时字符串：user_agent `"kudi-http-client/<ver>"`（options.rs:38）、panic 文案 `"kudi-http-client: reqwest build"`（各 SDK client.rs，如 audit-service-sdk/src/client.rs:27、file-service-sdk/src/client.rs:30）。下游 SDK 内部导入了 `KudiWebClient` 等（如 file-service-sdk/src/client.rs:3）。

### 3.2 Java 侧

`sdk/java/` 6 个模块目录：`digua-http-client`、`digua-notification-sdk`、`digua-token-client-sdk`、`digua-token-user-sdk`、`digua-user-client-sdk`、`digua-user-user-sdk`；Java 包 `io.digua.*`；类名 `KudiHttpClient`、`KudiHttpOptions`、`KudiHttpException`；`examples/java8-webapi`（`io.digua` + `KudiCoderProperties`）。

### 3.3 TypeScript 侧

npm 包（`packages/` + `sdk/*-services`）：`@digua/cli`、`@digua/contracts`、`@digua/http`、`@digua/iam-services`、`@digua/audit-services`、`@digua/file-services`、`@digua/notification-services`；发布脚本 `packages/cli/lib/sdk-publish.js:295-300`；公网 registry npmjs.org（`v*` tag）+ 内网 `npm.kudi.repos`。

### 3.4 CI / 构建 / 发布 / 脚本

`.github/workflows/core-crates.yml:19`（`cargo test --package digua_common_error`）、`dialect-matrix.yml:30,57,84`（`digua_common_db`）、`public-release.yml:65-70`（6 个 SDK `-p` 测试）、`:96-111`（`v*` tag → crates.io 公网发布；npmjs；docker.io 镜像）；`.gitlab-ci.yml:70,74,278`（`CODER_MAVEN_REGISTRY: http://mvn.kudi.repos`、`CODER_NPM_REGISTRY: http://npm.kudi.repos`）；`packages/cli/lib/sdk-publish.js`、`contracts/codegen/gen-ts.js`、`scripts/{check-service-standard,ci-local-run,test-logic}.js`、`.agents/skills/coder-sdk-publish-{maven,rust}/scripts/preflight.sh`。Docker 镜像名经 `release images --registry docker.io`（镜像 repo 命名需在 BRAND-04 核查——本次未发现镜像名含 digua/kudi 的直接证据，标记 F 待查）。

### 3.5 文档 / 历史（D 类，保留不改写）

`ADR-007-rename-to-digua.md`（历史决策）、`docs/superpowers/plans/2026-06-11-kudi-http-client-plan.md`、`docs/superpowers/specs/2026-06-11-kudi-http-client-design.md`、`artifacts/*` 11 个历史报告、`docs/` 152 个文件中的历史计划/交付记录、`done.md`/`TODO.md`/`WP-LMMS-…-DELIVERY.md` 等根级历史文档。**这些是已发生的历史事实，禁止改写**（任务书 §十）。

### 3.6 外部协议 / 数据标识（E 类，不能直接修改）

- **域名/registry**：`mvn.kudi.repos`、`npm.kudi.repos`（`.gitlab-ci.yml:70,74`）、`gw.kudi.repos`（文档示例 URL）——DNS/基础设施层，代码改名无效，需基础设施迁移决策（F 类倾向，待 Owner）。
- **环境变量**：`KUDI_GATEWAY_URL`（examples/java8-webapi/.../application.yml:8）——示例级；`CODER_MAVEN_REGISTRY`/`CODER_NPM_REGISTRY` 为中性名（无品牌）。
- **crates.io / npm / Maven 上的既有发布物**：已存在的包名与版本是外部事实，只能新增、不能改写。
- 协议字段/URL/Header：未发现携带 digua/kudi 的 **wire 字段**（contracts/ 的错误码/权限码为中性命名；HTTP wire 层无品牌字段）——E 类仅限上述 registry 域名与既有发布物。

### 3.7 分类统计（标识级，非文件级）

| 类别 | 数量（约） | 代表 |
|---|---|---|
| A 必须改名的品牌标识 | 24 Rust 包 + 6 Java 模块 + 7 npm 包 + 3 Rust 公开类型 + 5 类型别名 + 2 运行时字符串 + 目录/CI/脚本引用 | 见 3.1–3.4 |
| B 建议改名的内部实现标识 | panic 文案、示例 URL、注释内品牌词、`CODER_*` 无品牌无需改 | `kudi-http-client: reqwest build` 等 |
| C 需要兼容的公共 API | `KudiWebClient`/`KudiHttpError`/`KudiHttpOptions`/`SdkError`、6 个 SDK crate 的公开 API、Java `KudiHttpClient` 族、`@digua/http`+`@digua/contracts` 公共面 | 有活跃外部消费者（§4） |
| D 历史记录（保留） | ~165 个 docs/artifacts 文件 + ADR-007 + git 历史 | §3.5 |
| E 外部协议/数据标识 | mvn/npm.kudi.repos、gw.kudi.repos、crates.io/npm/Maven 既有发布物、`KUDI_GATEWAY_URL` | §3.6 |
| F 需 Owner 决策 | Docker 镜像 repo 命名核查、`gw.kudi.repos`/内网 registry 域名迁移、`KUDI_GATEWAY_URL` 是否随示例改弃、旧名清理时间表长度 | §12 |

## 4. 外部消费者调查（证据）

| 调查项 | 结果 | 证据 |
|---|---|---|
| `digua_http_client` 是否发布到 crates.io | **是**：2026-11-21 创建，2 个版本，最近更新 2026-12-08 | crates.io API `crates/digua_http_client` 实时查询 |
| 其他 digua_* crate 发布 | **是**：`digua_file_sdk`（2 版本）、`digua_iam_sdk`、`digua_token_sdk`（抽查确认）、`digua_common_db`、`digua_common_jwt`（2 版本）等 | crates.io API 抽查 5 个全部命中 |
| 其他仓库依赖 `digua_*` | **是**：Idevance/ai-pm workspace 依赖 crates.io/kellnr 的 `digua_file_sdk 1.9.0`、`digua_common_jwt 1.9.0`、`digua_common_consul 1.9.0`（tls-native；ai-pm/Cargo.toml + crates/pm-infrastructure + apps/pm-api） | ai-pm 本地检出 grep |
| 外部使用 `KudiWebClient` | **间接是**：ai-pm 经 `digua_file_sdk::FileClient`（内部封装 `KudiWebClient`）使用；直接 import 未见于本地仓（`KudiWebClient` 未被 ai-pm 直接引用） | ai-pm grep（docproc_store.rs:16,81-82、apps/pm-api/src/files.rs:36） |
| 外部使用 `KudiHttpError` | **间接是**：经 `SdkError` re-export（`digua_file_sdk::SdkError` 即 `KudiHttpError`） | 同上 |
| 私有 registry 依赖 | **是**：ai-pm 注释 "kellnr 发行版，与 lmms 上游同源"（apps/pm-api/src/files.rs:21）——内网 kellnr 分发 `digua_common_*` 1.9.0 | ai-pm 源码注释 + `.gitlab-ci.yml` 内网发布说明 |
| 文档/脚本/CI 使用旧路径 | **是**：§3.4 全部 CI/脚本引用 + docs-site 决策/指南 | §3.4 |
| Docker 镜像等旧品牌产物 | **未证实**：发布走 `release images --registry docker.io`，镜像 repo 命名未见 digua/kudi 直接证据 | 标记 F，BRAND-04 核查 |
| 无法确认的消费者 | crates.io 公网下载量/未知业务仓无法从本环境证实——**不假设不存在**；方案设计按"存在未知消费者"保守处理 | — |

本地可达仓扫描结果：ai-pm 135 文件命中（含依赖与文档）、ai-pm-frontend 38（`@digua/http`×32、`@digua/contracts`×6）、dev-ai-om 18（治理文档提及，非依赖）、smark-artifact-service 1（doc 注释引用 `digua_common_jwt` mint 流程，非依赖）、congition/mcp/smark-* 0。

## 5. Cargo / Rust API 兼容性分析

1. **Cargo package 改名 ≠ Rust API re-export**：`cargo` 依赖按 package name 解析。`idevance_http_client` 作为新 package 与 `digua_http_client` 是**两个独立 crate**：`pub use` 无法让下游的 `digua_http_client = "1.10"` 自动解析到新包。旧包名在 crates.io 永久存在；"兼容"只能是**保留旧包作为薄转发壳**（旧包新版本：内部 `pub use idevance_http_client::*;` + `#[deprecated]`），或者旧包停在末版。
2. **类型迁移**：Rust 内 `pub type IdevanceWebClient = KudiWebClient;`（或反向）可让两个名字同时编译——类型别名是源兼容的关键工具；`#[deprecated(since=…)]` 提供迁移期警告。结构体↔别名方向：应把**规范定义改为 Idevance 名**、旧名做 `pub type` 别名（下游 `use …KudiWebClient` 继续编译）。
3. **Workspace dependency**：workspace `Cargo.toml` 成员路径 `sdk/rust/digua-http-client`（Cargo.toml:28）与各 crate 间 `digua_* = { path = … }` 依赖（6 个 SDK 互无依赖；services/libs 大量 path+workspace 依赖）需随目录/包名联动——涉及全 workspace 联动改名的提交应**一次性原子完成**（BRAND-02/03 各自内部）。
4. **feature 名称**：`tls-rustls`/`tls-native` 为中性命名，无需调整。
5. **Cargo.lock**：包改名 → lock 内 24 条 `name = "digua_*"` 条目更名 + 依赖边重写；属机械变化，`cargo check` 全绿即验证。
6. **SemVer**：公开 API 类型重命名 + 弃用别名 = **minor 内可做**（新增名 + deprecated 别名，源兼容保留）；package name 更换对下游 Cargo.toml 是**破坏性变更**——旧包发一版 shim（版本 += minor）后，下游可按自身节奏迁移；完全移除旧包支持需 **major**。
7. **crates.io 发布与冲突风险**：`idevance_http_client` 等新名需先核查 crates.io 是否已被占用（本阶段未占用概率高，BRAND-02 实施前必须逐一核查）；`v*` tag 公网发布 + 内网 kellnr 双轨都需要同步新名（BRAND-04）。
8. **下游迁移顺序**：ai-pm（Rust）与 ai-pm-frontend（TS）是已知消费者——在旧 shim 版本发布后，由各仓自主排期迁移；迁移完成前旧包不得删除。

## 6. 三种方案比较

| 维度 | A 直接改名 | B 新名优先+旧名兼容 | C 内部先改+外部窗口后迁 |
|---|---|---|---|
| 兼容性 | **破坏**：ai-pm 三依赖 + 前端 `@digua/http` 立即断；未知 crates.io 消费者断 | 好：新旧并存，下游自选节奏 | 最好：公开面短期不动，切换在协调的 major 边界 |
| 实施成本 | 中（一次到位但面大） | 高：双包双发 + shim 维护 | 中低：先内部（类型别名/文档/CI），公开切换延后集中做 |
| 下游改造成本 | 立即且强制 | 分摊、自主节奏 | 集中在 major 边界，一次性 |
| 发布风险 | 高（crates.io 名占 + kellnr/npm/Maven 四轨同步断裂） | 中（新名首发 + shim 版本两轨） | 低（切换时才动发布物，且已有 shim 预案） |
| 维护成本 | 低（长期） | 中（窗口期双包） | 中（别名/shim 生命周期管理）+ 窗口明确可收敛 |
| 未来扩展 | 立即统一 | 立即统一 + 渐进收敛 | 统一，但公开面滞后一个 major |

## 7. 最终推荐方案（唯一）

**推荐方案 C，公开切换阶段采用 B 的兼容机制**——即：

1. **BRAND-02/03 阶段**：Rust 侧新增规范 Idevance 类型（`IdevanceWebClient`/`IdevanceHttpError`/`IdevanceHttpOptions` 为规范定义），旧 `Kudi*` 名改为 `pub type` 别名并 `#[deprecated]`；**Cargo package 名与目录暂不改**（`digua_http_client` 继续 1.10.x → 1.11）。
2. **BRAND-04 阶段**：文档/CI/脚本中的非历史引用统一为 idevance 表述（CI 里的 `digua_common_db` 等包名在 BRAND-05 包改名前不动）。
3. **BRAND-05 阶段（下一 major，如 2.0）**：Cargo package/目录改为 `idevance_*` 并发布新包；同时发布**旧 `digua_*` 薄转发壳版本**（`pub use idevance_*::*` + deprecated），旧壳保留到声明的兼容期结束（建议 ≥2 个季度或下游迁移确认）；TS 侧同步 `@idevance/*` 新 scope + `@digua/*` deprecated。

**理由**：① crates.io 名字永久占用 + ai-pm（kellnr 三依赖）与前端 `@digua/http` 活跃消费 → 方案 A 立即造成不可回收破坏；② B 与 C 的唯一实质差异是"新包何时发布"——在尚无迫切外部压力下，先完成零破坏的内部统一（类型别名、文档、运行时字符串），把 registry 层的多轨发布成本集中到一个协调好的 major 边界，风险最低且给下游确定的迁移锚点；③ 类型别名使 HTTP-03 等在途工作免于二次修改（见 §10）。

**明确不推荐**：方案 A（生态破坏不可回收）；纯方案 B（在无外部压力时提前承担双包双发维护，且与 C 相比无补偿收益）。

## 8. 新旧命名映射表（候选，最终以 BRAND-02/03 实施前核验为准）

| 当前 | 目标 | 层面 | 兼容手段 |
|---|---|---|---|
| `digua-http-client`（目录）/ `digua_http_client`（包） | `idevance-http-client` / `idevance_http_client` | Cargo/目录（BRAND-05） | 旧包发 shim 版 |
| `KudiWebClient` | `IdevanceWebClient` | Rust 类型（BRAND-02） | `pub type KudiWebClient = IdevanceWebClient` + deprecated |
| `KudiHttpError`（+5 别名） | `IdevanceHttpError`（+`IdevanceAuthError` 等） | Rust 类型（BRAND-02） | 同上 |
| `KudiHttpOptions` | `IdevanceHttpOptions` | Rust 类型（BRAND-02） | 同上 |
| `SdkError` | 不变（已中性） | — | — |
| user_agent `"kudi-http-client/<ver>"` | `"idevance-http-client/<ver>"` | 运行时字符串（BRAND-02） | 无兼容需求（诊断值） |
| `digua_file_sdk`/`digua_iam_sdk`/`digua_token_sdk`/`digua_audit_sdk`/`digua_notification_sdk` | `idevance_file_sdk`/… | Cargo（BRAND-03/05） | 旧包 shim |
| `digua_common_*`（18 包） | `idevance_common_*` | Cargo（BRAND-03/05） | 旧包 shim |
| `sdk/java/digua-*`、`io.digua`、`KudiHttpClient` 族 | `idevance-*`、`io.idevance`、`IdevanceHttpClient` 族 | Java（BRAND-03，Maven 坐标迁移） | 旧坐标保留 + 新坐标发布 |
| `@digua/{cli,contracts,http,iam-services,audit-services,file-services,notification-services}` | `@idevance/*` | npm（BRAND-04/05） | 旧包 deprecated 提示 + 双发布窗口 |
| `mvn.kudi.repos` / `npm.kudi.repos` / `gw.kudi.repos` | 基础设施域名（F） | 基础设施 | 不在本方案内；Owner 另行决策 |
| `KUDI_GATEWAY_URL` | F（示例级） | 示例 | 随示例更新决策 |

## 9. SemVer 分析

- **BRAND-02（类型改名+别名）**：新增规范名 + deprecated 旧别名 → **minor**（源兼容保持，`#[deprecated]` 仅告警）。
- **BRAND-03（其余 SDK 内部类型同样处理）**：各自 **minor**。
- **BRAND-05（Cargo 包改名）**：对旧包下游是**破坏性**——因此旧包发布 shim 终版（minor）并声明弃用时间表；新包从 `1.0.0`（或延续主版本线，建议新名 `1.0.0` 起步以明确"新 crate"身份，Owner 决策点）。移除旧 shim 需再次 major/弃用期满。
- **crates.io 冲突**：`idevance_*` 名占用核查是 BRAND-02/05 实施前置检查；crates.io 无法转移/复用他人名。
- **Java/npm**：Maven 坐标与 npm scope 同理——新坐标发布、旧坐标弃用窗口。

## 10. 分阶段迁移路线图 与 HTTP-03 依赖关系

```
BRAND-01（本评估）→ [HTTP-03 Phase 2：File SDK 迁移到 digua_http_client 1.10/KudiWebClient]
                 → BRAND-02（http-client 内部品牌：Idevance 类型 + deprecated 别名 + 运行时字符串/文档）minor
                 → BRAND-03（其余 Rust SDK + Java SDK 内部品牌）各 minor
                 → BRAND-04（文档/CI/发布脚本的 idevance 表述；registry 域名问题上报 Owner）
                 → BRAND-05（下一 major：Cargo 包/目录改名 + 旧包 shim + npm/Maven 新坐标；兼容期结束清理）
```

**HTTP-03 应在 BRAND-02 之前完成实施**（顺序建议即任务书 §七 关注点）：
1. 方案 C 的类型别名保证：HTTP-03 落在 `KudiWebClient` 上的代码在 BRAND-02 后**继续编译**（`KudiWebClient` 成为 deprecated 别名），File SDK 无二次迁移成本；
2. 反之若 BRAND-02 先行且做公开改名，HTTP-03 将同时面对"传输逻辑迁移 + 更名 API"双变量；
3. HTTP-03 评估已就绪（PR #84，能力零缺口），先落地可让 File SDK 尽早摆脱私有 `bytes_http`，BRAND-02 的改名面也因此少一个直接 reqwest 消费者。

## 11. 测试与验收方案（适用于 BRAND-02/03/05 各实施 PR）

| 测试 | 命令 | 通过条件 |
|---|---|---|
| Workspace 全量 check | `cargo check --workspace` | exit 0，零错误 |
| Workspace 全量测试 | `cargo test --workspace --no-fail-fast` | 全部 result ok（含既有白名单逻辑测试） |
| Debug/Release | `cargo test -p <crate> --release --no-fail-fast` | 同上（release 亦全绿） |
| Clippy | `cargo clippy --workspace --all-targets -- -D warnings` | 零警告（deprecated 别名自身不得触发新告警——必要时 crate 级 allow 评审说明） |
| Formatting | `cargo fmt --all -- --check` | 零 diff |
| TLS 双轴 | `cargo test -p <crate> --no-default-features --features tls-native`（及默认 rustls） | 全绿 |
| 下游依赖编译 | `cargo check --workspace` + ai-pm 侧（协同验证）：`cargo check -p pm-api`（ai-pm 仓，shim 发布后验证 kellnr/crates 解析） | exit 0 |
| 旧名兼容测试 | 新增：`use <旧名>` 编译测试 + `#[deny(deprecated)]` 下仍可编译（非 deny 场景） | 编译通过 + deprecation 警告存在 |
| 新名独立使用 | 新增：`idevance_http_client`（BRAND-05 后）独立 crate 消费测试 | 编译 + 功能冒烟通过 |
| Cargo metadata | `cargo metadata --no-deps` | 包名/路径符合预期清单 |
| 发布包名与依赖解析 | `node packages/cli/bin/coder.js release sdk rust --registry crates.io --dry-run` | dry-run 列出且仅列出新名包 |
| CI workflow 路径 | grep 检查 `.github/workflows/*` 引用与实际包名一致 | 零失效引用 |

## 12. 风险与未决问题

| # | 级别 | 内容 | 处置 |
|---|---|---|---|
| R1 | 高 | crates.io 名字永久占用：`digua_*` 已发布且存在未知公网消费者 | 采用方案 C；旧包 shim 终版 + 弃用时间表；BRAND-02/05 前逐一核查 `idevance_*` 可用性 |
| R2 | 高 | ai-pm 活跃消费 `digua_file_sdk/common_jwt/common_consul 1.9.0`（kellnr） | BRAND-05 需与 ai-pm 协同排期；kellnr 双轨同步 |
| R3 | 中 | `@digua/http`（ai-pm-frontend ×32）TS 侧切换 | BRAND-04/05 双发布窗口 + deprecated |
| R4 | 中 | kellnr / mvn.kudi.repos / npm.kudi.repos / gw.kudi.repos 基础设施域名迁移 | **Owner 决策**（不在代码方案内） |
| R5 | 中 | 与 2026-12-18 "保留 digua_*" 既往约束的方向变化 | 本文档即决策载体；批准后既往约束由 BRAND 路线取代（历史记录不改写） |
| R6 | 低 | Docker 镜像 repo 命名未证实含旧品牌 | BRAND-04 核查（F） |
| R7 | 低 | `idevance_*` crates.io 名可用性 | 实施前逐一核查 |
| R8 | 低 | deprecated 别名的 clippy 告警面 | 实施时以 crate 级 allow + 说明处理 |

**未决问题（需 Owner 决策）**：① 是否批准方案 C 及 BRAND-02…05 路线；② HTTP-03 Phase 2 先行确认；③ 基础设施域名（R4）迁移方向；④ BRAND-05 新包起始版本策略（新名 1.0.0 vs 延续版本线）；⑤ 旧名兼容期长度。

## 13. 验收标准（本评估）

- [x] 725 个命中文件全部分类归属（A/B/C/D/E/F，§2–§3 统计 + 明细）
- [x] 公共 API（`KudiWebClient`/`KudiHttpError`/`KudiHttpOptions` + 别名 + 6 SDK/Java/npm 公开面）均有兼容性分析（§5/§8）
- [x] Cargo package 与 Rust crate 命名分别分析（§5.1 明确两者非同一件事）
- [x] 外部依赖风险有实时证据（crates.io 查询、ai-pm/前端本地检出、kellnr 注释）
- [x] 唯一推荐方案（方案 C + B 式兼容窗口，§7）
- [x] HTTP-03 先后关系明确（先 HTTP-03 后 BRAND-02，§10）
- [x] 风险与未决问题公开（§12，含 5 项 Owner 决策点）
- [x] 本 PR 仅含评估文档，无实现代码/manifest/CI 变更
