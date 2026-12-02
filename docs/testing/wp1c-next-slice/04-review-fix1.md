# WP-1C-03 Stage-A — 独立复审问题修订报告（FIX1）

**状态：READY FOR INDEPENDENT REVIEW**
**分支：** `research/wp1c-03-stage-a-oauth-client-assessment`（在原分支继续修订，未另开并行分支）
**修订前 HEAD：** `318bdc30d61f5c95a0d9b0353d0cd7fae29e72f6`
**交付基线：** `bd5722f8ea0b9c0132f376bd15af72ba0802487f`（2026-12-02 核验为 `github/main` HEAD）
**证据基线（R1）：** `984be8f5c3dd5d4cda3c2c3cf5c3057fc4e8f146`（未合并分支 `test/wp0-test-inventory-baseline`）
**范围：** 只修订评估/架构/实施计划文档；未修改生产代码、测试代码、Cargo 配置、数据库迁移、CI YAML 或 `scripts/test-logic.js`。
**原则：** 原始评估结论保留；复审发现不掩盖，全部在本文登记并给出落点。

## 1. 原始复审问题与修复对应表

| 编号 | 复审问题 | 修复落点 | 处置 |
|---|---|---|---|
| P1-01 | WP-0 文档/artifact 不在交付分支与 main，证据链不可独立复现 | `01-candidate-assessment.md` §2（来源表、R1 核验、差异表、统一口径）；本文 §2 | 已修 |
| P1-02 | 沿用 test-kit 但未考虑白名单、`PKG_FEATURES`、`--check` 仅 warning | `03-implementation-plan.md` §2 配置表、§5 三后端拆 target、§7 验收命令；本文 §3 | 已修 |
| P1-03 | “完整字段写回”歧义，可能越界更新 secret hash / user_id / expires_at | `02-recommended-architecture.md` §3.1 白名单、§4/§5 同步；`03` §3/§5/§7；本文 §4 | 已修 |
| P2-01 | 错误转换边界不清 | `02` §7.1 | 已处理 |
| P2-02 | `ClientView` 迁移后的兼容导出 | `02` §7.2 | 已处理 |
| P2-03 | Clock 与 `created_at` 职责不清 | `02` §7.3 | 已处理 |
| P2-04 | A/B/C/D 候选证据口径不一致 | `01` §2.4 + §3 候选对比表（统一来源/层级/墙钟/收益列） | 已处理 |

## 2. P1-01：证据链与 R1 `984be8f5` 核验

### 2.1 核验结果

- `984be8f5c3dd5d4cda3c2c3cf5c3057fc4e8f146` = `Merge pull request #49 from luqizheng/review/wp0-inventory-corrections-r1`，父提交 `10800bcc…`（原始 WP-0）与 `7abe25d7…`（R1 更正末提交）。
- 原 WP-0 文档/artifact 来自 `10800bcc`（分支 `test/wp0-test-inventory-baseline`）；被测代码 commit 是 `8381301b…`（当时的 main，现 main `bd5722f8` 的祖先）。
- R1 只改统计/方案文档：`10800bcc..984be8f5` 的 artifact 差异仅 `classification-notes/ntf-prue-sdk-nonrust.md` 两行；`execution-baseline-token_service.md`、`execution-baseline-notification_service.md`、`layer-aggregate.json` 的 blob ID 未变。候选 target 时间因此可直接回溯原始 artifact。
- 这些材料**仅存在于未合并分支**；交付分支、`bd5722f8` 与 `github/main` 均不含它们，已按此如实表述。

获取方式：

```bash
git fetch https://github.com/luqizheng/lmms.git test/wp0-test-inventory-baseline
git show 984be8f5:docs/testing/WP-0-R1-INDEPENDENT-REVIEW-CORRECTIONS.md
git show 984be8f5:docs/testing/artifacts/execution-baseline-token_service.md
git show 984be8f5:docs/testing/artifacts/execution-baseline-notification_service.md
git show 984be8f5:docs/testing/artifacts/layer-aggregate.json
git show 984be8f5:docs/testing/artifacts/machine-env.json
git grep -E '^#\[(tokio::)?test' 984be8f5 -- services/token-service/tests/oauth_client_test.rs
```

### 2.2 关键数据复核（未改数字，只验证来源）

| 数据 | 值 | 原始来源 |
|---|---:|---|
| OAuth Client target Pass 1 / Pass 2 | 9,879 / 8,850 ms，13 passed | `execution-baseline-token_service.md`，blob `7dcd9970…` |
| Membership Projection Pass 1 / Pass 2 | 14,843 / 7,065 ms，8 passed | `execution-baseline-notification_service.md`，blob `1a367e7c…` |
| Service JWT Grant Pass 1 / Pass 2 | 20,724 / 15,109 ms，21 passed | `execution-baseline-token_service.md` |
| Grant Atomicity Pass 1 / Pass 2 | 9,026 / 5,334 ms，8 passed（默认臂 MySQL 8 例；PG 8 例另计） | `execution-baseline-token_service.md` + 分类原始报告 |
| OAuth Client 用例拆分 | 13 = 11 DB 驱动 + 2 纯函数 | `classification-notes/token-api-gateway.md` §token-service 及“特别识别”第 6 条 |
| 全仓默认臂 | 194 targets / 1,278.6 s / 1096 passed / 14 failed / 3 ignored | `layer-aggregate.json`，blob `7257b9dd…` |

测试函数计数回归：`oauth_client_test` 13、`membership_projection_test` 8、`internal_users` 6、`internal_membership` 7、`permission_create` 1、`tenant_register` 5、`service_jwt_grant_test` 21、`service_jwt_grant_atomicity_test` 16（8 MySQL + 8 PG），与 R1 分类文档一致。

### 2.3 R1 与原口径差异及采用理由

R1 将可 Mock 候选 `≈114` 收敛为 `88`（37 + 51 已映射）、L1 `88/532` 改为 `95/573+2 ignored`、L4 `560.7 s/44%` 改为 `543.343 s/42.5%`，并明确 InMemory 可见性、MySQL 共享库默认禁用及 Java/JS/E2E 统计口径。采用 R1 因其以原始 `layer-aggregate.json` 与逐文件映射为依据；候选级用例数/层级/target 墙钟未被 R1 改写，且已逐项回查。

## 3. P1-02：CI 测试发现机制的具体配置要求

| 类别 | 必须登记的位置 | 禁止做法 | 验收 |
|---|---|---|---|
| InMemory L2 + InMemory Contract | `scripts/test-logic.js` 的 `PURE_TEST_FILES.token_service`；若保留 `required-features`，同步 `PKG_FEATURES.token_service = ['test-kit']` | 只新增文件不进白名单；把 DB 测试放进 PURE | `--check` 无新增 `UNCLASSIFIED`；`test:logic` 日志含 `--test <name>` 且用例数 > 0 |
| MySQL Contract | 独立 target，登记 `INFRA_TEST_FILES`；由 MySQL job 执行 `cargo test --package token_service --features test-kit` 并设 `TEST_MYSQL_HOST/PORT` | 靠 `test:logic` 或 warning 发现；缺 env 静默 skip | CI 日志出现该 target 且 0 failed |
| PostgreSQL Contract | 独立 target，登记 `INFRA_TEST_FILES`；PG token job 命令改为 `--features postgres,test-kit`；缺 `TEST_PG_URL` 即失败 | 用 InMemory 代替 JSONB/PG 验证 | CI 日志出现该 target 并完成 JSONB 往返断言 |
| `--check` 门槛 | exit 0 之外必须断言新增文件无 `UNCLASSIFIED`（存量 20 条历史告警不扩大） | 把 exit 0 当作已发现 | `node scripts/test-logic.js --check 2>&1 | tee …` + 对新增文件名的零匹配断言 |

现状证据：`scripts/test-logic.js:101-103` 的 `PKG_FEATURES` 只有 `digua_common_config`；`--check` 当前输出 20 条 `UNCLASSIFIED` 警告但 exit 0；`dialect-matrix.yml` 的 MySQL job 未跑 `token_service`，PG token job 只带 `--features postgres`。上述文件本次均未修改，列入实施阶段硬任务。

## 4. P1-03：replace 字段白名单

当前 `oauth_client_svc.rs:276-289` 的 UPDATE 只写 7 列：

- **允许更新**：`name`、`permissions`、`grant_types`、`access_token_ttl_sec`、`refresh_token_ttl_sec`、`status`、`updated_at`。
- **定位键不更新**：`client_id`。
- **明确排除**：`client_secret_hash`、`user_id`、`expires_at`、`created_at`。replace 前后逐值不变；入参 `Client` 即便带新值也不得写回。
- **独立入口**：`client_secret_hash` 只经 `update_secret_hash`；`user_id` / `expires_at` 当前无更新入口，未来若需要须新增独立操作与 Contract，不得隐式并入 replace。
- **Contract 断言**：三侧（InMemory/MySQL/PG）均在 replace 前记录三字段（建议含 `created_at`），replace 后断言完全不变，并断言白名单字段按预期变化。

## 5. P2 处理结果

| 项 | 结论 |
|---|---|
| P2-01 错误转换 | `OAuthClientStoreError` 复用 `TokenStoreError::into_sqlx_error` 语义：`Database(e)` 原样、`Backend(msg) → sqlx::Error::Protocol(msg)`；service 兼容入口仍返回 `sqlx::Error`，不改 HTTP 错误码/语义 |
| P2-02 ClientView | 类型与 `From<ClientRow>` 迁到 `models::oauth_client`，在 `service/oauth_client_svc.rs` 保留 `pub use` 兼容导出；`routes/admin.rs` / `routes/api_key.rs` 无需改；继续不含 secret hash |
| P2-03 Clock/时间 | INSERT 的 `created_at`/`updated_at` 由 DB 默认值生成；replace/reset_secret 的 `updated_at` 由 service 从 Clock 取 `now()` 显式传入；Store 不取时间；InMemory 用 `ManualClock` 保证可重复，SQL Contract 不要求时间戳逐值相等 |
| P2-04 候选口径 | `01` §3 统一为“测试数量与层级 / target 墙钟（Pass1/Pass2）/ 证据来源 / 风险 / 结论”五列；B、D 的多个 target 不与 A、C 单 target 直接相加；PG 臂单列；“可节省时间”全部标为实施后复测项 |

## 6. 修改文件清单

| 文件 | 变更 |
|---|---|
| `docs/testing/wp1c-next-slice/01-candidate-assessment.md` | 重建证据链、R1 核验、口径差异、候选对比表统一 |
| `docs/testing/wp1c-next-slice/02-recommended-architecture.md` | replace 白名单、错误/ClientView/Clock 边界 |
| `docs/testing/wp1c-next-slice/03-implementation-plan.md` | CI 发现任务与验收命令、三后端 Contract 拆分、不变断言 |
| `docs/testing/wp1c-next-slice/04-review-fix1.md` | 新增：复审问题修复对应表与交付证据汇总 |

禁止范围（生产代码、测试代码、Cargo、迁移、CI YAML、`scripts/test-logic.js`、其他业务模块）均未改动。

## 7. commit 与远程 HEAD

本次修订 commit SHA 与推送后的远程 HEAD 以最终交付报告和 `git log -1` / `git ls-remote` 输出为准；推送目标为原分支 `research/wp1c-03-stage-a-oauth-client-assessment`，不创建 PR、不合并、不修改 main。

## 8. 剩余风险

1. WP-0 证据仍在未合并分支；独立复审者需按 §2 的 fetch/show 命令获取，文档内已提供精简摘要但无法替代原始 artifact。
2. `--check` 的 `UNCLASSIFIED` 仍是 warning；本次不改脚本，只能把“零新增告警”写为验收门槛，依赖实施阶段与复审执行。
3. 当前 CI 未运行 token-service 的 MySQL Contract，PG job 也未带 `test-kit`；实施阶段若漏改 CI YAML，新增测试仍可能不被发现。
4. InMemory 的 LIKE/collation 与真实数据库不等价，方言语义仍须由真实 MySQL/PG target 保证。
5. 本轮收益仍为预估值；任何墙钟节省必须在实施后按 R1 同口径复测。

## 9. 最终状态

**READY FOR INDEPENDENT REVIEW。**

本次修订完成**不代表获得实施授权**。Candidate C OAuthClientStore 必须再次通过独立复审，并取得人工明确批准后，才能开始实施。
