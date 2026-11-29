# Bootstrap FIX-R1 加固：grant 批量事务 Verify 与失败状态持久化显式化

> 日期：2026-11-29
> 关联：`docs/bootstrap-deploy.md`、PR #28 `feat/bootstrap-backend`、
> 前序提交 `77b5a305`（FIX-R1 首轮落地）
> 范围：`services/token-service`（ensure-grants 事务）、`services/iam-service`
> （Bootstrap 失败状态持久化）及其测试
> 风险：低（错误路径与测试改动；不改任何业务顺序、凭据契约、迁移机制与
> 跨服务调用边界）

---

## 1. 背景与范围裁决

FIX-R1 首轮（`77b5a305`）已落地三项修复的主体。本次对照任务书复核后，
只收紧两处**成功/失败管理**的缺口；V011/V012 迁移维持首轮实现不动。

**范围裁决（用户，2026-11-29）**：迁移不引入任何结构核对/防御机制——
"同名对象建错、列类型不符"这类异常现场不值得防御，删库重新初始化即可。
迁移只需要做好两件事：部分执行后重跑能补齐缺失对象、重复执行幂等。
首轮的哨兵表 + 按名探测 + 缺啥补啥已满足，本次不再改动。
曾在本轮尝试的"每启动全量结构核对 + 同名不符预期拒绝启动"方案已回退。

## 2. 缺口与修复

### 2.1 P2-01：ensure-grants 事务的 Verify 不成立（token-service）

首轮 `handle_ensure_grants` 已是单事务（整体回滚的骨架正确），但有两处
成功/失败判定不严格：

- 插入后读回的行**无条件**放进 `ensured` 并返回 200——读回 `None` 或
  `status != active` 时也当成功上报，插入的返回值被丢弃。
- `provision_system_grant_tx` 吞掉唯一约束冲突并继续执行，该分支在
  PostgreSQL 事务内**不可能成立**：PG 事务内任一语句报错后事务进入
  aborted 状态（实测后续语句以 `25P02` 失败），"吞掉冲突继续 Verify"
  必然失败。这是死分支，不是并发处理。

修复：

1. **Verify 必须成立**：插入恰 1 行、读回的行存在且 `status == active`，
   三者都满足才计入 `ensured`；任一不满足 → error 日志 + 整体回滚 +
   返回 500。
2. **事务内不吞唯一约束冲突**：`provision_system_grant_tx` 直接传播错误。
   双方言统一为"并发窗口下本次请求失败并回滚，调用方重试即命中
   Check-first 幂等"。删除死分支，行为更简单。
3. 事务体抽为 `ensure_all_grants`；失败路径显式 `rollback()`（回滚自身
   的错误进日志，向上返回的仍是导致失败的原因）。

**响应契约不变**：`ensured` / `conflicts` 结构与语义同改动前。

### 2.2 P2-02：0 行更新必须显式判定（iam-service）

首轮已做到：`mark_step_failed` 错误不静默吞（`persist_step_failure`）、
三处持久化都检查行数。缺口：

- 任务书要求"更新 0 行时，必须明确判断是正常幂等场景还是状态/记录
  不存在"——首轮只报"affected N rows"，没有区分原因。
- 持久化失败的 error 日志不带原始业务失败摘要：此刻库里该步骤仍是
  `running`、没有 `last_error`，日志是唯一的失败原因来源。
- `persist_step_progress` / `mark_completed` 的 0 行检查在
  `BootstrapService` 私有方法里，任务书点名的这两个场景没有测试。

修复（全部在错误路径，成功路径零改动）：

1. `require_one_row(stage, rows)`：持久化 UPDATE 必须恰命中 1 行；0/多行
   时回查记录实际状态（`describe_record`：一条 SELECT，报"记录不存在"
   或"记录状态 = X"），写入 error 日志与返回的 `Internal` 错误。
   当前状态机下不存在"0 行的正常幂等场景"（记录总在执行前创建，每次
   持久化都伴随 steps 变化与 `updated_at` 推进），0 行一律异常，回查只
   给原因、不改变判定。
2. `persist_step_failure` 的失败分支补记原始失败摘要 `summary`
   （`map_failure` 产出的静态错误码，不含凭据/敏感内容）。
3. 持久化 + 行数检查抽为可测函数 `persist_step_state` /
   `finalize_completion`（与既有 `persist_step_failure` 同模式），
   `run_steps` 的调用顺序与状态机不变。

## 3. 测试计划（真数据库，MySQL 8.0 + PostgreSQL 16）

`ensure_grants_atomicity_test`（token-service，双方言各 6 例）：

| 场景 | 断言 |
|---|---|
| 全部不存在 | 全部创建成功，active + system_managed |
| 第二条插入被注入失败（触发器） | 整体 500，第一条不留行；解除后重试全部创建 |
| 第二条插入成功但以 disabled 落库 | 事务内 Verify 识别 → 整体 500，两条都不留行；解除后重试全部创建 |
| 全部已存在且 active | 幂等成功，既有行一字不改（钉住 updated_at 断言） |
| 部分已存在 | 只补齐缺失项 |
| 一条 disabled + 一条缺失 | disabled 上报 conflict 且不被启用；缺失项照常提交（conflict 不触发回滚） |

disabled 语义另有 `bootstrap_fresh_deploy_test`（MySQL）覆盖。

IAM 持久化（`bootstrap_test` / `bootstrap_pg_test`，双方言各新增 1 例）：

| 场景 | 断言 |
|---|---|
| 步骤失败 + 持久化成功 | 原业务错误透传 + 落 failed（既有用例） |
| 步骤失败 + 持久化失败 | Internal，带 request_id（既有用例） |
| `persist_step_progress` 0 行：记录不存在 | Internal + 原因"does not exist" |
| `persist_step_progress` 0 行：状态前置不满足（completed） | Internal + 原因"status = completed" |
| `mark_completed` 0 行（记录不存在） | Internal + 原因 |
| `persist_step_state` / `finalize_completion` 正常路径 | Ok、状态正确落库 |

既有全流程用例（首次成功、依赖失败恢复、无凭据恢复等）覆盖"正常完成
和失败路径不受影响"。

**经 `bootstrap()` 入口的 0 行注入**：不可确定性注入（记录获取与持久化
之间无可注入间隙；记录状态恒为 running/failed，前置条件必满足），以
函数级真库测试覆盖，如实标注。

### V011/V012（维持首轮实现，无代码改动）

首轮已具备的真库覆盖继续有效：
- 全新库执行、重复执行幂等（MySQL 断言索引不重复；PG 断言二次
  `ensure_schema` 无错）、
- V011 表已存在索引缺失 → 补齐（双方言，既有数据保留）、
- V012 列缺失/索引缺失 → 补齐（双方言）。
未覆盖项（按范围裁决不做）："同名对象不符预期报错"仅由 CREATE 语句的
数据库原生报错兜底（重名索引/重名列双方言都会硬错），不做应用层结构核对。

## 4. 不在本次范围

- V011/V012 迁移机制改动（含哨兵表、结构核对——前者维持，后者明确不做）。
- `libs/common-db` 的 `after_release` 会话基线守卫。
- 任何已移除的并发控制机制；Bootstrap Password 契约；S01–S07 顺序；
  S02 认领机制；跨服务调用在事务外；显式触发恢复。
- OpenAPI：不改路由、DTO 与响应结构，预期零漂移。

## 5. 验证结果

提交 `85290bba`（PR #28，Draft/Open），GitHub CI **11/11 检查全绿**
（3 个 release 发布 step 按 Draft 预期 SKIPPED）：`generate-and-check`
（OpenAPI 零漂移）、`test-logic`、`test-mysql`、`test-postgres`、
`test-sqlite`、`test-services`、`test-services-postgres (iam|token|rest)`、
`test-common-error`、`Validate release candidate`。

本地（MySQL 8.0 / PostgreSQL 16 真库）：

| 套件 | 结果 |
|---|---|
| token `ensure_grants_atomicity_test`（双方言） | 12/12 |
| token `bootstrap_fresh_deploy_test`（MySQL） | 5/5 |
| token lib | 94/94 |
| token 全量集成 target（postgres feature） | 全绿 |
| iam `bootstrap_test`（MySQL） | 11/11 |
| iam `bootstrap_pg_test`（PG） | 7/7 |
| iam 迁移恢复（双方言，首轮实现复验） | 5/5 |

`cargo fmt --check`、双方言 `clippy --all-targets -- -D warnings` 干净。

Verify 用例的**突变验证**：临时放松 Verify 条件（去掉 `active` 断言）后，
`verify_failure` 两个方言用例立即转红（disabled 行被当作 ensured 上报），
恢复后复绿——用例确实覆盖目标缺陷。

标记为不可确定性注入的项：经 `bootstrap()` 入口的 0 行注入（见 §3 说明）。
