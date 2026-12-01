# WP-LMMS-CONSUMER-BOOTSTRAP-FIX1 交付报告

修复外部消费者（ai-pm / artifact-service）服务身份初始化链路：配置与代码断裂、Bootstrap Token 明文存储、生产静默回退 dev 凭证。

- 分支：`fix/consumer-bootstrap-initialization`（基线 github/main `54ef3420`）
- commits：`1ca4fd27`（修复主体）→ `97ca47f0`（test-logic 白名单）→ `0dc9582c`（交付报告）→ `c95b6aae`（CI 证据更新）→ **`681cc276`（HEAD，authz bad-signature 测试确定性修复）**
- PR：Draft https://github.com/luqizheng/lmms/pull/38（未合并、未发布）
- CI：**HEAD `681cc276` 轮 11/11 job 全绿**（test-logic 3m55s；见 §8）
- 设计 spec：`docs/superpowers/specs/2026-12-01-consumer-bootstrap-init-fix1-design.md`

## 1. 修复前的配置链路

```
运维按 .env.example 配置：
  IAM_DEV_BT=... FILE_DEV_BT=...
  SERVICE_BOOTSTRAP_TOKENS=${IAM_DEV_BT},...,${FILE_DEV_BT}   ← CSV 聚合
  SERVICE_BOOTSTRAP_OWNERS=iam-service,...,file-service
        │
        ▼
docker-compose-services.yml（两部署单元相同）
  environment: SERVICE_BOOTSTRAP_TOKENS / SERVICE_BOOTSTRAP_OWNERS 传入容器
        │
        ▼
token-service（PR#30 之后）
  ❌ 代码已删除这两个 CSV env 的读取 → 静默忽略
  ❌ SERVICE_BOOTSTRAP_FILE 未设置 → resolve_seed_source 静默回退
     DEFAULT_DEV_BOOTSTRAP（7 个硬编码 dev token）
        │
        ▼
后果：生产部署 .env 里配的强随机 token 全部无效，token_bootstrap_tokens
表里是 dev-bt-* 公开值；.env.example 注释却宣称"fail-closed 拒绝启动"。
叠加问题：token_hash 列存明文；rotate(grace=0) 不清上轮 #old 宽限行。
```

涉及文件（修复前状态）：
- `examples/docker-deploy{,-full}/.env.example`：CSV 教程 + 失实注释
- `examples/docker-deploy{,-full}/docker-compose-services.yml`：传 CSV env、无 seed 挂载
- `infrastructure/lmms-dev/docker-compose.yml`：`SERVICE_BOOTSTRAP_FILE` 被注释
- `services/token-service/src/models/bootstrap_token.rs`：明文写入/校验、静默回退
- `services/token-service/AGENTS.md`、`docs-site/guides/*`：仍描述 CSV env 与明文列

## 2. 修复后的配置链路

```
生产（examples/docker-deploy{,-full}）：
  config/token-service/service-bootstrap.json（宿主机维护，不入库，
  模板 *.json.example；start.sh 预检存在，缺失 die + cp 指引）
        │ :ro bind mount
        ▼
  SERVICE_BOOTSTRAP_FILE=/app/bootstrap/service-bootstrap.json
  SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT="false"（显式 fail-closed）
        │
        ▼
token-service 启动
  ├─ CSV env 非空且 FILE 未设置 → 拒绝启动 + 1:1 迁移指引
  ├─ FILE 未设置且未 opt-in   → 拒绝启动（绝不静默用 dev 默认）
  ├─ seed JSON 解析：非法/重复 owner/空 token → 拒绝启动
  ├─ 落库：token_hash = SHA-256(明文)（V008 起）
  └─ iam/notification 自身调用的 SERVICE_BOOTSTRAP_TOKEN（单数 env）
     值 = seed 文件中对应 owner 的 token（.env.example 已注明）

dev（infrastructure/lmms-dev）：
  services/token-service/config/service-bootstrap.json（入库，dev 固定值，
  明确标记 dev-only）→ compose 启用 SERVICE_BOOTSTRAP_FILE 指向该挂载
```

dev 回退语义：内置 `DEFAULT_DEV_BOOTSTRAP` 仍存在，但必须显式
`SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT=true`（仅 dev 栈 opt-in），默认拒绝启动。

## 3. Compose 部署模式验证结果（docker compose config）

| 单元 | 模式 | 文件链 | 结果 | 展开检查 |
|---|---|---|---|---|
| docker-deploy-full | prod | docker-compose.yml + services.prod.yml | ✅ exit 0 | FILE env + `:ro` bind mount + ALLOW_DEV_DEFAULT=false 均正确展开 |
| docker-deploy-full | remote | docker-compose.yml + services.remote.yml | ✅ exit 0 | 同上（remote overlay 不清 token-service 挂载） |
| docker-deploy-full | base | docker-compose.yml | ✅ exit 0 | 同上 |
| docker-deploy | prod | docker-compose.yml + services.prod.yml | ✅ exit 0 | 同上 |
| docker-deploy | remote | docker-compose.yml + services.remote.yml | ✅ exit 0 | 同上 |
| docker-deploy | base | docker-compose.yml | ✅ exit 0 | 同上 |
| infrastructure/lmms-dev | base | docker-compose.yml | ✅ exit 0 | SERVICE_BOOTSTRAP_FILE=/app/config/service-bootstrap.json |

start.sh / start.ps1 fail-closed 预检实测（两单元均验）：

| 场景 | 结果 |
|---|---|
| seed 文件缺失（其余 env 齐） | ✅ die + `cp ...json.example` 指引 |
| `SERVICE_BOOTSTRAP_TOKENS`/`OWNERS` 非空 | ✅ die + 迁移到 JSON 指引 |
| 配置齐全 | ✅ 通过预检进入正常启动流程 |

## 4. 明文迁移方案及验证证据

**方案（V008，双方言）**：`RustMigrationStep::V008BootstrapTokenDigest`
（rust_step 先于 SQL 哨兵表 `token_migration_v008_applied`）：

1. 逐行读 `(owner, token_hash)`；64 位纯 hex → 视为已是摘要跳过（系统内
   token 一律 40 位字母数字，判别可靠），否则覆盖为 `sha256_hex(原值)`。
2. 逐行自动提交 → 任意中断重跑安全（已转换行自然跳过）；rust_step 失败 →
   迁移停机、marker 不建立、可重试，正式数据不损坏。
3. 日志只统计行数，token/摘要值永不打印。
4. 认证侧 `find_active_owner_by_token`：摘要等值查询 miss 后按原始输入
   兜底一次（pre-V008 明文行，命中 warn）——迁移失败 / `MIGRATIONS_REQUIRED=false`
   的存量库不掉认证；**不改变已有 token 的值**（哈希的是存储形态，凭证
   本身不变，正在使用中的服务无感）。

**验证证据**（`tests/bootstrap_seed_config_test.rs::v008_converts_plaintext_rows_to_digests_and_auth_still_works`）：
强制把两行改回明文 → 跑 rust_step → 两行变摘要 → 原明文认证命中 →
再跑一遍（幂等）摘要不变。另有 `pre_v008_plaintext_row_still_authenticates_via_fallback`
验证兜底路径。

**恒定时间比较评估**：认证为 SQL 参数化等值匹配 SHA-256 摘要。输入侧可控
的是明文，摘要值不可预测；无法在不掌握摘要的情况下构造逐位时序探测，
等值索引查找不泄漏可伪造凭据的信息（与 GitHub/GitLab token digest 同型）。
明文兜底读仅覆盖存量明文行（读取的是"输入=存储值"的精确匹配），同样
不构成摘要前时序泄漏。

## 5. AI-PM 与 Artifact Service 初始化测试

| 测试 | 断言 |
|---|---|
| `consumer_seed_file_initializes_ai_pm_and_artifact_service` | 9 owner（7 内部 + ai-pm + artifact-service）seed 后全部 active；两消费者的明文 token 均可认证到正确 owner |
| `seed_does_not_overwrite_existing_owner` | 二次 seed 换 token 值被忽略（rotate 唯一通路），旧 token 仍有效 |
| `missing_file_is_generated_with_random_tokens_and_seeded` | 文件缺失 → 自动生成随机 40 位 secret → 落库摘要、DB 无明文 |
| `seeded_db_stores_digest_not_plaintext` | token_hash == sha256(明文) 且 != 明文 |
| `admin_create_stores_digest_and_plaintext_works_once` | 管理面 create：明文只返回一次、DB 存摘要、明文可换发 JWT（sub=ai-pm） |
| `seed_defaults_is_idempotent_and_does_not_overwrite_existing_owner`（既有，适配） | 幂等 + 运维 rotate 过的行不被覆盖 |

## 6. Audience Grant 测试（P1）

机制已存在（`is_allowed` 签发面 fail-closed、grant 管理面、V006 审计）——
未重复实现，提供矩阵证据：`tests/consumer_grant_matrix_test.rs`。

| 断言 | 结果 |
|---|---|
| ai-pm → iam-service / file-service / audit-service / notification-service | ✅ 4 条授权均 200 换发成功 |
| artifact-service → file-service | ✅ 200 |
| ai-pm → token-service / prue_backend；artifact-service → iam-service / audit-service | ✅ 403 明确拒绝（无通配、无隐式授权） |
| grant 创建走管理面 ops | ✅ `system_managed=false` + 同事务审计行（create/success ×4 断言） |
| disable 后立即停发 | ✅ 403 |

## 7. Migration 与兼容性说明

- **forward-only**：新增 `V008__bootstrap_token_digest.sql`（MySQL/PG 双版，
  只建哨兵表），未改任何已发布迁移。
- **存量部署升级路径**：换镜像 → `ensure_schema` 顺序执行 V008（自动把
  存量明文行转摘要）→ 认证无缝（token 值不变，只是存储形态变化）。
  若迁移被跳过（`MIGRATIONS_REQUIRED=false`），认证兜底读保持旧凭证可用
  并打 warn 提示。
- **旧 CSV env 部署**：升级后启动即失败并给出明确迁移指引（把 CSV 对 1:1
  迁入 seed JSON，删除两个 env）——不再无提示失效。dev 值与生产随机值两
  种存量都覆盖。
- **API 兼容性**：seed/create/rotate 的请求与响应契约不变（明文仍只返回
  一次）；唯一行为变化是 `rotate(grace=0)` 现在同时清除上一轮宽限遗留
  `#old` 行（语义缝隙修复，"立即失效"名副其实）。
- 迁移状态端点 `/token/internal/migrations/state` 已同步 V008 描述符。

## 8. 质量验证与 CI

本地（worktree，host MSVC，共享 MySQL 127.0.0.1:33306）：

| 项 | 结果 |
|---|---|
| `cargo test -p token_service`（34 targets / 314 用例） | ✅ 全绿（新增 13 集成 + 8 纯单测） |
| `cargo fmt --all --check` | ✅ |
| `cargo clippy -p token_service --all-targets -- -D warnings` | ✅ |
| `cargo check -p token_service --features postgres` | ✅ |
| `node scripts/check-service-standard.js` | ✅ |
| `node scripts/check-spec.js` | ✅ |
| `node scripts/contracts-gen.js --check` | ✅ in sync |
| `node scripts/check-db-naming.js` | ✅ |
| `dump-openapi-specs.js` + `git diff -- services/*/openapi.yaml` | ✅ 无漂移（路由未动） |
| `node scripts/test-logic.js`（白名单纯测试） | ✅ PASSED（861s，no infra touched） |
| `test-logic.js --check` | ✅ 本任务三个测试已分类进 INFRA_TEST_FILES（main 既有 17 个 UNCLASSIFIED 属历史欠账，本 PR 未扩面） |
| `cargo test --workspace --no-fail-fast -j4` | 见下 |

workspace 全量（`--no-fail-fast`，共享 MySQL/Redis）：215 个测试 target ok；
唯一失败是 **13 个用例、全部同一环境根因**——testcontainers 起容器报
`CreateContainer(... 找不到网络路径)`（`audit_service::login_risk_test` 1 例 +
`libs/common-event` 12 例：consumer_redelivery / rabbit_integration /
ephemeral_subscribe / enqueue_writes_trace_id / perm_epoch）。这些用例走
testcontainers 自起容器路径，属本机 Docker 网络环境限制（已知事实：
testcontainers 本机不可用；test:logic 白名单明确不执行它们）；同批测试在
CI（`test-services` / `test-services-postgres`）全部通过。本 PR 未触碰
audit-service 与 libs/common-event。

CI（GitHub Actions；PR #38 checks 2026-12-01 实测。**最终 HEAD `681cc276` 轮：
11/11 job 全绿**（test-logic 3m55s / validate 2m29s）。过程中的 CI 轮次：
`97ca47f0` 与 `0dc9582c` 同为 13/13 pass；`c95b6aae` 轮 test-logic 红一次——
根因是 `libs/authz::verify_aud_test::bad_signature_returns_401` 的既有
flaky（把签名首字符替换为 'A'，原首字符恰为 'A' 时概率 1/64 签名未变、
token 仍合法），与本次修复代码无关（同代码前两轮绿）；已按 jwt-ctx
`af37ba4b`（PR #31）同款手法修复为确定性翻转并随 `681cc276` 入库。

| Workflow / job（681cc276 轮实测） | 结果 |
|---|---|
| Core Rust Crate Tests（test-common-error / test-mysql / test-postgres / test-sqlite） | ✅ pass（20s / 51s / 48s / 47s） |
| test-services | ✅ pass（2m47s） |
| test-services-postgres (iam / rest / token) | ✅ pass（2m58s / 3m12s / 3m5s） |
| Logic Tests (no infra)（test-logic / generate-and-check） | ✅ pass（3m55s / 57s） |
| OpenAPI Generation Validation | ✅ pass（含于 generate-and-check） |
| Database Dialect Matrix | ✅ pass（含于 test-mysql / test-postgres / test-sqlite） |
| Validate release candidate (no publishing) | ✅ pass（2m29s；publish 类 job skipping = 无 tag 不发布，符合 Draft 预期） |

SHA 匹配证据：`gh api .../actions/runs?branch=fix/consumer-bootstrap-initialization`
各 tip（`97ca47f0` / `0dc9582c` / `681cc276`）的 workflow run `head_sha`
与本地 `git log -1 --format=%H` 逐字一致。

## 9. 剩余风险

1. **存量部署升级即失败**（有意 fail-closed）：仍传 CSV env 或未提供 seed
   文件的部署升级到本版本后 token-service 拒绝启动——错误信息含明确迁移
   步骤，但发布说明必须提示"先备好 seed JSON 再升级"。
2. **64-hex seed token 会被当作摘要跳过迁移**：文档已注明不要在 seed 文件
   用 64 位 hex 字符串当 token（系统生成值不受影响）。极端人为配置下该行
   升级后将无法认证（需运维改值重 seed）。
3. **明文兜底读是长期兼容面**：只要 DB 存在明文行就可用明文认证。V008 已
   转换存量；手工 INSERT 明文行仍会被兜底命中（warn 可观测）。后续大版本
   可移除兜底读。
4. **`*_DEV_BT` 与 seed 文件双处维护**：iam/notification 的调用 token 仍由
   env 传递，值必须与 seed 文件一致（.env.example 与文档已注明）——两处
   不一致的症状是该服务调 token-service 401。彻底单源需 SDK/compose 侧
   改造，超出本任务范围。
5. seed 文件在宿主机以明文存在（设计如此：明文只在文件与一次性响应里），
   安全性依赖宿主文件权限与备份策略（12-security-operations.md 已有红线）。
