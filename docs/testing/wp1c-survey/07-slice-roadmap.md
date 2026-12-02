# P0-7 全仓 Store 切片总清单与路线图（最终交付物）

**状态：SURVEY DRAFT —— 待用户确认切片顺序后方可进入 P1 实施**
**核对基线：** research/wp1c-03-stage-a-oauth-client-assessment HEAD（= github/main `bd5722f8` + docs）
**调查日期：** 2026-12-02
**输入：** 本目录 01（盘点+实测）/ 02（聚合）/ 03（方言）/ 04（白名单）/ 05（模板）/ 06（建库成本）+ `docs/testing/wp1c-next-slice/01-candidate-assessment.md`（WP-1C-03 Stage-A 评估）

## 1. 排序原则

1. 单表无事务优先（WP-1C-03 结论：OAuthClientStore 第一刀）。
2. 跨表事务 / 行锁 / 方言分歧大的（Membership Projection、Grant Atomicity、tenant_register）排后或标记暂缓。
3. 收益（可迁 L2 用例数 × target 墙钟）与风险（P0-3 C 级密度）加权；**白名单（04 §5）是硬约束，任何切片不得触碰**。
4. 每切片一分支、先 spec 后代码（Step 0-5 见任务书，对齐 WP-1C-01/02 范式，模板见 05）。

## 2. 切片总清单

| # | 服务 | 候选 Store | 覆盖表 | 可迁 L2 用例（来源 target） | 保留真库用例 | 双方言风险 | 优先级 |
|---|---|---|---|---|---|---|---|
| S1 | token | **OAuthClientStore** | token_oauth_clients | ~11（oauth_client_test 13 中 11 DB 驱动） | Contract MySQL 1 库 + PG 臂抽样（jsonb 绑定/ON UPDATE/collation） | 低-中（JSON/JSONB B、LIKE B、ON UPDATE C 已缓解） | **P0 第一刀（Stage-A 评估毕）** |
| S2 | file | FileStore 写路径补全（save/delete/presign/cleanup 进 Store） | file_files + file_presign_urls | ~15-20（upload_hash 5、tenant_isolation 5、query_files 12 收口旧断言、local_storage 1） | ~4-6（pg_correctness 3 保留 PG 版 + Contract） | 低（src 无事务；LIKE B 已有 DP 模板） | **P0 第二刀（最大安全收益区）** |
| S3 | notification | AnnouncementStore 读视图子域（list_for_user/mark_read/unread_count） | ntf_announcements+deliveries+reads（JOIN 读） | ~6-8（rest_handler_test 17 中读路径部分） | upsert/ON CONFLICT Contract + publish 白名单全保留 | 中（JOIN A/B 边缘、upsert B） | P1 |
| S4 | prue | MenuConfigStore | prue_menu_configs | ~6-8（menu_config_service_test 6 + models 5 中非事务部分） | publish 两语句事务（PG/pg_roundtrip 保留）+ ETag 语义 Contract | 中（三方言；时钟 C、ETag 需等价复刻） | P1（三方言模板试点） |
| S5 | audit | EventStore + OperationLogStore | audit_events + audit_operation_logs | ~2-4（pg_roundtrip 幂等 upsert/清理分档） | upsert 幂等(:99)/列形状(:148) 真库保留 | 低-中（upsert B、retention 字面量时间 C 新发现——清理路径留真库） | P2（收益小，可顺手） |
| S6 | iam | InternalUserQueryStore（只读） | iam_users（读） | ~8-10（internal_users 6 + internal_membership 7 中查询断言部分） | HTTP 认证组合用例保留真库（评估 B：边界混合） | 中（GROUP_CONCAT B、collation B） | P2（**实施前需再做一次 Stage-A 级评估**） |
| H1 | notification | ProjectionStore | ntf_user_projection | — | 全保留 | 高（FOR UPDATE、JSON 删除语义分歧 C、乱序守卫） | **暂缓**（WP-1C-03 裁决） |
| H2 | token | ServiceJwtGrantStore | token_service_jwt_grants + audit | — | 全保留（grant atomicity 白名单） | 高 | **暂缓** |
| H3 | token | BootstrapTokenStore | token_bootstrap_tokens + audit | — | 全保留（V007/V008 锁序白名单） | 高 | **暂缓** |
| H4 | iam | TenantStore / BootstrapStore / RoleStore+PermissionStore / OrgStore | 六表事务 / 步骤恢复 / RBAC 四表 | — | 全保留（tenant_register/bootstrap 白名单） | 高 | **暂缓** |
| H5 | notification | AnnouncementStore publish 链 + WelcomeFlow | 五表 + outbox 同事务 | — | 全保留 | 高 | **暂缓** |

## 3. 优先级理由（逐条）

- **S1**：WP-1C-03 Stage-A 已完成四候选评估并明确推荐（`wp1c-next-slice/01-candidate-assessment.md` §4）；单表、无跨表事务、13 用例中 11 个 DB 驱动可转 L2；残余风险都有现成模板（file 的 LIKE DP、PG 迁移静态断言）。
- **S2**：file-service src 层**没有任何多语句事务**（04 §1.5），是白名单风险为零的最大区；WP-1C-02 已交付读路径 Store + LIKE 匹配器 + contract 双臂模板，写路径只是同一模式的延伸；WP-0 基线 query_files/upload_hash/tenant_isolation 三 target 一遍合计 ~32s（12.6+9.8+9.5s），是单服务内收益最高的低风险面。
- **S3**：rest_handler_test 17 用例是 notification 最大 target；读视图子域（JOIN + upsert 已读）无 FOR UPDATE、无 outbox；publish 链（04 §5 白名单）完整绕行。风险点 unread upsert（B）需双方言 Contract。
- **S4**：单表但三方言 + publish 原子切换（C）——作为「三方言 Store」模板试点价值大于测试提速收益本身；menu_config_service_test 已跑 sqlite::memory:，是天然过渡。
- **S5**：audit 测试资产少（3 文件 6 用例），提速收益小；但 audit_events 幂等 upsert 与 OperationLog 清理是独立小切片，可作为低风险练手或并入其他批次。
- **S6**：internal_users/internal_membership 两 target Pass 1 合计 ~60s（WP-0 Top-15），收益可观；但 WP-1C-03 评估 B 结论「认证/HTTP/SQL 混合、边界不集中」——必须先收窄为**纯只读查询 Store** 并重做评估，否则重蹈「一个 IAM Store 横跨多边界」覆辙。
- **H1-H5**：全部触碰白名单（04 §5）或 P0-3 C 级密集区（FOR UPDATE / JSON 删除语义分歧 / 六表事务 / outbox 同事务）；WP-1C-03 已明确 A（Projection）与 D（Grant）暂缓。这些域内可以做的只有「授权判定等少量纯决策逻辑拆出」（评估 D §3.4），不构成 Store 纵切。

## 4. 全局收口收益模型（引用 06）

- 现状：每全量遍 MySQL 建库+全迁移 ~299 次、PG ~61 次；共享实例已积累 MySQL 1409 / PG 155 个残留库（无清理）。
- 目标态（S1-S6 完成）：新增 L2 用例零 DB；Contract 每方言每 Store 1 库；白名单保留用例维持真库。建库次数从 ~360/遍降至 ~几十次/遍。
- 墙钟收益：逐切片实施后同机同口径复测声明（纪律：不预估承诺）；L2 参照成本 = WP-1C-01 InMemory 13 用例 0.14s。

## 5. 实施路线图

```
批次一（P0 低风险纵切）
  S1 OAuthClientStore ──→ S2 File 写路径收口   （可并行两分支，先后独立交付）
批次二（P1）
  S3 notification 读视图 ──→ S4 prue 三方言试点
批次三（P2，需补充评估）
  S5 audit 小切片 ──→ S6 IAM 只读查询 Store（先 Stage-A 级再评估，通过才实施）
持续暂缓
  H1-H5（白名单保护区；待真实业务需求出现且普通事务被证明不足时按 AGENTS.md 复杂度门槛重议）
```

每个切片执行任务书 Step 0-5：基线测量 → 只抽 Store 原测试零改动 → InMemory+Contract → 迁 L2+收口（引用 04 §5 白名单 + §6 边缘可议清单逐条裁决）→ 同口径复测+全量门禁 → 交付报告。

## 6. 全程纪律（重申）

- P0 阶段零代码改动（本目录文档为唯一产出）；本清单**未经用户确认不进入实施**。
- 所有耗时数字同口径实测；禁止估算或声称未验证的收益。
- Windows 本机约束：`CARGO_BUILD_JOBS=4`、workspace 测试 `-j4`、共享 DB env（`TEST_MYSQL_HOST/PORT` + `REDIS_URL` + `TEST_PG_URL`）、PG 全量 `RUST_TEST_THREADS=2`。
- 跨表事务/行锁/双方言语义分歧未裁决的切片暂停并输出风险说明，不强行 Mock、不「顺手修正」生产行为。

## 7. 待用户确认的决策点

1. **切片顺序**是否按 §2 表（S1→S2 优先，S3/S4 次之，S5/S6 需补充评估，H 暂缓）？
2. **S6 的前置评估**是否接受（IAM 只读查询 Store 先做 Stage-A 级候选评估再实施）？
3. **共享实例残留清理**（MySQL 1409 + PG 155 个 `test_%` 库一次性 DROP + fixture 加 best-effort DROP）是否授权在 P1 期间执行？
4. PresignUrlStore 边界二选一：并入 FileStore（S2 一并做）或独立切片（02 §3.6）——建议并入。
