# WP-1C-S6 IAM 只读 Store（IamDirectoryStore）候选评估

**日期：** 2026-12-02
**结论：❌ 否决——本轮不实施**（任务书约定：评估通过才实施；否决只交本文档，合法收官）
**调查基线：** github/main `bd5722f8`

## 1. 评估范围（任务书锁定）

`routes/internal_users.rs`（284 行）+ `routes/internal_membership.rs`（149 行）背后的只读查询：

| 查询 | 实现位置 | 方言双臂 |
|---|---|---|
| `get_claims`（user→roles/permissions/cross_tenant） | `user_svc.rs:758` + `fetch_claims_mysql/pg`（`:969/:988`） | ✔（QueryBuilder 双臂 + 2 次 JOIN 查询） |
| `list_by_role` / `list_by_dept`（分页 id 列表 + COUNT DISTINCT） | `user_svc.rs:669/:712` | ✘（单份 SQL） |
| `batch_get_by_ids`（动态 IN） | `user_svc.rs:573` + `fetch_users_by_ids_mysql/pg` | ✔（QueryBuilder 双臂） |
| `list_by_org_and_role` / `list_users_by_role_with_details` | `user_svc.rs:602/:635` | ✘ |
| `membership_bootstrap`（GROUP_CONCAT/STRING_AGG 聚合） | `routes/internal_membership.rs:88/:116` | ✔（逗号无空格已对齐） |

## 2. 判定：能否抽独立只读 trait 而不横跨认证/HTTP/写事务？

**不能以合理代价做到。** 三个硬证据：

1. **类型边界横跨写路径**：候选方法返回 `UserResponse`（经 `UserService::to_response` 转换，逻辑在 UserService 内）；行类型 `UserRow` / `UserClaimsRow` 同时被 create/update/delete 等写事务方法使用（`user_svc.rs` 全文 994 行、34 处 DB 调用）。抽只读 trait 必须把行类型与转换逻辑挪到 store 或做类型共享——两条路都把「只读 Store」的边界拖进 UserService 的写事务域，与 WP-1C-03 Stage-A 评估 B 的原始结论（「认证/HTTP/SQL 混合、边界不集中」）一致，该结论在当前代码结构下仍然成立。
2. **改动面/收益比失衡**：抽取需动 6 个方法 + 4 个方言双臂 helper + 2 个行类型，横跨 service 与 routes 两层（约 250 行改动）；而可安全迁 L2 的断言 ≤8-10 条——`internal_users_test`(6) + `internal_membership_test`(7) 的大多数断言是 HTTP 状态码/鉴权（service-jwt 401、mesh intention denied）+ DB 组合，按纪律必须保留真库，抽 Store 后不等价。
3. **白名单误伤风险**：IAM 的 `pg_roundtrip_test:67,:117,:212,:352`（RETURNING/STRING_AGG/JSONB 方言保真）与候选查询同文件同表域，是 survey 04 §5 白名单区；同一切片内迁移测试极易触碰。tenant scoping（`and_tenant`）与 keyword 无转义 LIKE（collation B 级）进一步收窄可等价覆盖面。

## 3. 对比参照（为何 S1-S5 通过而 S6 不通过）

| 维度 | S1-S5（已实施） | S6 |
|---|---|---|
| SQL 位置 | 单文件域（svc/db.rs/store） | service+routes 两层、4 个双臂 helper |
| 行类型 | Store 专属 DTO 或已隔离 | UserRow/UserResponse 与写路径共享 |
| 可迁断言 | 11/15/6/5/4（HTTP 组合之外） | ≤8-10（组合用例为主） |
| 白名单密度 | 低（file/audit 零事务；token/notification 切片绕行白名单） | 极高（iam 是事务最密集服务） |

## 4. 处置

- `internal_users_test` / `internal_membership_test` 全部**保留真库原样**（零改动）。
- 白名单（survey 04 §5 IAM 段）不受影响。
- 若未来要重启此切片，前置条件：①`UserService` 拆分（读模型与写事务分离、`UserRow` 归属 store）；②GROUP_CONCAT/STRING_AGG 输出格式 InMemory 等价实现 + collation 缺口文档化。届时按本文件 §1 清单重新评估。
