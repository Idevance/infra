# P0-4 事务原子性与并发白名单

**状态：SURVEY DRAFT（P0 只读调查产物）**
**核对基线：** research/wp1c-03-stage-a-oauth-client-assessment HEAD（= github/main `bd5722f8` + docs）
**调查日期：** 2026-12-02
**用途：** 本清单是后续切片收口旧 DB 测试时的**保护清单**——列入 §5 的用例永不迁 InMemory。

## 1. src/ 全部事务清单

### 1.1 iam-service（事务最密集）

| 事务位置 | 操作序列（表顺序） | 外部 HTTP 混入 |
|---|---|---|
| `tenant_svc.rs:36`（MySQL）/`:128`（PG） | `iam_tenants`→`iam_users`(admin)→`iam_roles`(tenant_admin)→`iam_role_permissions`(全部 enabled)→`iam_user_roles`→outbox×2（`IamUserRoleAssigned`、`IamTenantCreated`）→COMMIT | 无 |
| `auth_svc.rs:146/166` | 登录成功：仅 outbox `IamLoginSucceeded`（`iam_login_logs` INSERT 在事务外 `:131`） | 无 |
| `auth_svc.rs:481/516` | 登录失败：`iam_login_logs` + outbox `IamLoginFailed` 同事务 | 无 |
| `role_svc.rs:184/224`（update） | `iam_roles` UPDATE→（禁用时）outbox `IamPermissionChanged` + 逐用户 `IamUserRoleUnassigned` | 无 |
| `role_svc.rs:298/335`（delete） | 软删 + outbox×2 同事务 | 无 |
| `role_svc.rs:406/433`（assign_permissions） | `iam_role_permissions` 全量 DELETE→逐条 INSERT→outbox | 无 |
| `role_svc.rs:533/612`（assign_user_roles） | **`iam_users` SELECT FOR UPDATE**（`:538/616`）→diff→逐角色 outbox unassigned→DELETE→INSERT→逐角色 outbox assigned→`IamPermissionChanged` | 无 |
| `permission_svc.rs:58/87, 258/292, 359/389` | permissions CRUD +（状态变化时）outbox `IamPermissionChanged` | 无 |
| `user_svc.rs:144/201`（create） | `iam_users`→outbox `IamUserCreated`→`iam_role_permissions`→outbox `IamUserRoleAssigned` | 无 |
| `user_svc.rs:437/468`（delete） | 软删 + outbox `IamUserDeleted` | 无 |
| `org_svc.rs:329/373, 439/472` | 组织软删/分配 + outbox `IamUserDeptChanged` | 无 |
| `bootstrap/executor.rs:52` | `iam_bootstrap_init_requests` INSERT + `SELECT LAST_INSERT_ID()`（MySQL 臂同连接同事务） | 无 |
| `bootstrap/admin_steps.rs:236`（S02 首管理员）/`:487`（S03/S04 绑定） | 见 §2.2 | 无 |

**关键正面证据**：跨服务 HTTP（token provisioning）刻意放在事务外——`admin_steps.rs:9-11` 注释、`token_steps.rs:109-142` 无事务持有。**全部事务均未混入外部 HTTP**（符合 AGENTS.md 事务原则）。

### 1.2 token-service

| 事务位置 | 操作序列 |
|---|---|
| `db.rs:256`（V008） | 见 §2.4 |
| `db.rs:382`（V005 PG 事务性 DDL） | 单事务 ADD PRIMARY KEY |
| `routes/internal_bootstrap.rs:177`（ensure-grants） | 见 §2.3 |
| `routes/bootstrap_token_admin.rs:236/291/359/430` | create / rotate（FOR UPDATE + `#old` INSERT + 主行 UPDATE + audit）/ set_status / delete——均为「锁行→变更→审计 INSERT→COMMIT」 |
| `routes/service_jwt_grant_admin.rs:232/295/391` | grant create/set_status/delete 同款：`token_service_jwt_grants` 变更 + `token_service_jwt_grant_audit` 同事务，FOR UPDATE 闭锁 TOCTOU |

### 1.3 notification-service

| 事务位置 | 操作序列 |
|---|---|
| `db.rs:242/275` | create：`ntf_announcements` + `ntf_announcement_recipients` |
| `db.rs:641/647` | 批量 deliveries INSERT IGNORE |
| `db.rs:703/740`（publish tx2） | `SELECT status FOR UPDATE` 二次守卫→deliveries→status='published'→outbox enqueue |
| `db.rs:796/817`（tx1） | header FOR UPDATE 读后 COMMIT（释放锁再解析接收人） |
| `db.rs:855/893, 952/985, 1035/1073` | projection apply_* 三事件：FOR UPDATE 读 last_event_at→乱序丢弃/UPDATE/INSERT |
| `db.rs:1129/1152` | replace_projection：按 tenant DELETE→逐条 INSERT |
| `service/announcement_service.rs:111/177` | welcome：见 §2.6 |

### 1.4 prue_backend

`menu_config_svc.rs:241/260/277`（publish，三方言臂）：全表 `is_active=false` UPDATE→目标行激活 UPDATE→COMMIT（`:233-237` 注释：两语句必须原子，否则并发发布出现无激活窗口）。

### 1.5 file-service 与 audit-service：**src/ 无任何事务**

- file 上传 = 对象写 + 单条 INSERT + 失败补偿删对象（`services/file.rs:229-241`）；删除多条 autocommit（`:266-270,386`）。
- audit 清理单条 DELETE（`cleanup.rs:84,135`）；consumer 入库单条幂等 upsert（`consumer.rs:35-44`）。

### 1.6 libs/common-event（跨服务 outbox 基础设施）

- `outbox.rs:187-191`：`enqueue` 必须运行在调用方事务内（trait 注释：outbox 与业务写入同事务是 transactional outbox 的全部意义）。
- `outbox.rs:290-309`：`claim_batch` 自带事务：begin→`FOR UPDATE SKIP LOCKED`→commit（at-least-once）。
- `outbox_archive.rs:138/270`：归档在单连接 session 锁（MySQL `GET_LOCK` `:93` / PG advisory lock `:225`）下 `INSERT SELECT`→`DELETE`→COMMIT。

## 2. 重点保护对象

### 2.1 跨服务审计写：同事务 outbox 入队（iam → audit/notification 消费）

入口统一 `AnyTx` 包装（`outbox.rs:53-58`），enqueue SQL 方言幂等（MySQL `ON DUPLICATE KEY UPDATE id=id` ↔ PG `ON CONFLICT (event_id) DO NOTHING`，`outbox.rs:123-134`）。iam 调用点：`tenant_svc.rs:94-119`、`auth_svc.rs:146-190,481-547`、`user_svc.rs:144/201,437/468`、`role_svc.rs` 四处、`permission_svc.rs` 三处、`org_svc.rs` 两处、`admin_steps.rs:348-369,574-588`；helper `membership_event.rs:16-89`、`perm_change.rs:23-63`。回滚原子性已有直接测试证明：`permission_changed_test.rs:445 assign_permissions_rolls_back_on_pk_violation`。

### 2.2 iam tenant_register 多表事务 + bootstrap 步骤事务

- **tenant_register**（`tenant_svc.rs:20-226`）：单事务六表/事件写入；slug 唯一冲突按方言映射 `DuplicateTenant`（MySQL `23000` `:231-238`，PG `23505` `:242-249`）——依赖真实唯一约束错误码。
- **bootstrap S02**（`admin_steps.rs:220-400`）：认领分支→幂等恢复+密码验证→平台空表 COUNT→`iam_users` INSERT→**同事务** outbox `IamUserCreated`→原子认领 `UPDATE ... WHERE admin_user_id IS NULL`（`executor.rs:153-168`，V012 唯一索引兜底）→事务内 Verify 密码哈希。任何一步失败显式 ROLLBACK（`finish_admin_tx` `:172-197`）；锁等待/语句超时（MySQL 1205、PG 55P03/57014）映射可重试 Timeout（`executor.rs:186-201`）。
- **bootstrap S03/S04**（`admin_steps.rs:480-589`）：fail-closed 解析→绑定幂等 COUNT→INSERT→同事务 outbox。
- **恢复状态机**：`executor.rs:92-149`（`persist_step_progress` / `mark_step_failed` / `mark_completed`，`status IN ('running','failed')` 守卫 + rowcount 校验）+ 无凭据恢复读取 `claimed_admin_user_id`（`:171-182`）。

### 2.3 token ensure_grants / grant 管理事务

- **ensure-grants 批量原子性**（`internal_bootstrap.rs:170-255`）：Check（事务内读）→缺失 INSERT（`provision_system_grant_tx`，PG 事务内不吞唯一冲突 `:416-419`）→**事务内 Verify** 读回必须 active 且恰 1 行（`:219-244`）→COMMIT/ROLLBACK。
- **grant CRUD 与审计同事务**（`service_jwt_grant_admin.rs:225-460` + `service_jwt_grant.rs:385-554`）：P1-02 契约「业务变更与成功审计同事务，失败整体回滚」；FOR UPDATE 闭锁先查后改（`:439-453`）；`system_managed` 保护由条件 UPDATE/DELETE 在 SQL 内原子兜底（`:360,378,494,514`）；锁下 `affected=0` 视为内部异常 fail-closed 回滚（`service_jwt_grant_admin.rs:346-352,435-439`）。

### 2.4 bootstrap 迁移恢复（V005/V007/V008 + iam V011/V012）

- **V007** = `token_bootstrap_token_audit` 审计表（`db.rs:132-140`，幂等 DDL）；语义由 §1.2 admin 事务保护。
- **V008**（`db.rs:141-151` 注册，`:175-233` 实现）：三轮有界重扫 + `v008_convert_owners_locked`（`:244-314`）**单事务内 parent-first、`#old`-second 行锁序**（`:262-284` 全部主行 FOR UPDATE→`:288-310` 再锁 `#old` 行），与 `rotate_tx`（`bootstrap_token.rs:778+`）持锁顺序一致防死锁环（`db.rs:236-243` 注释）；3 轮后仍有明文→拒绝建立 marker（`:230-232`）；marker 缺失即可重跑、已转换行跳过（`:209-212`）。
- **V005**（`db.rs:316-401`）：重复检测 fail-closed + 主键三分支 + PG 事务性 DDL。
- **iam V011/V012**：bootstrap 表结构/唯一索引存在性恢复（`bootstrap_migration_recovery_test.rs` 驱动）。

### 2.5 notification membership projection

增量事件（`db.rs:843-1116`）FOR UPDATE + last_event_at 乱序守卫；replace_projection（`:1118-1182`）DELETE→INSERT 单事务（PG 显式 `$3::jsonb` `:1160-1164`）。

### 2.6 其他同事务链

- welcome 公告（`announcement_service.rs:88-249`）：幂等标记 upsert + 公告 + recipient + delivery + outbox 全在一个事务；重复投递事务内短路。
- publish 双事务（`db.rs:660-783`）：tx1 锁 header 后提交释放锁→本地投影解析→tx2 再锁 + 幂等 deliveries + status + outbox。
- prue publish 原子切换（§1.4）。
- file 上传无 DB 事务（补偿式）；audit 无 DB 事务。**不在白名单**。

## 3. FOR UPDATE 全部位置（src 生产代码）

| 文件:行 | 锁对象 |
|---|---|
| iam `role_svc.rs:538/616` | `iam_users` 行（assign_user_roles 双臂） |
| token `db.rs:266/292` | V008 迁移锁序第 1/2 段（主行/`#old` 行） |
| token `models/bootstrap_token.rs:743` | rotate/set_status/delete 前置锁 |
| token `models/service_jwt_grant.rs:448` | grant set_status/delete 前置锁 |
| notification `db.rs:708/745` | publish tx2 二次守卫（双臂） |
| notification `db.rs:802/823` | tx1 header 锁（双臂） |
| notification `db.rs:857,895,954,987,1037,1075` | projection last_event_at（3 事件 × 双臂） |
| libs/common-event `outbox.rs:148` | claim_batch `FOR UPDATE SKIP LOCKED` |

相关非 FOR UPDATE：`outbox_archive.rs:93/225` MySQL `GET_LOCK` / PG advisory lock（session 级互斥，同样只有真库能验证）。

## 4. 事务/锁/恢复 → 测试映射

- ensure-grants → token `ensure_grants_atomicity_test.rs`（MySQL 6 + PG 6）
- grant 审计同事务 + 行锁并发 → `service_jwt_grant_atomicity_test.rs`（8 例，注入审计表故障 `:92-100`）；`service_jwt_grant_admin_test.rs`（race `:1467/:1544/:1655/:1730`）；`service_jwt_grant_test.rs`（`:362-620`）
- bootstrap token admin（V007）→ `bootstrap_token_admin_test.rs`、`bootstrap_token_admin_pg_test.rs`、`bootstrap_digest_auth_test.rs`
- V008 锁序恢复 → `bootstrap_v008_concurrency_test.rs`（8）、`bootstrap_v008_concurrency_pg_test.rs`（9）、`bootstrap_seed_config_test.rs`
- V005 → `mysql_grant_unique_test.rs`、`pg_grant_unique_test.rs`；marker → `migration_marker_test.rs`；启动播种 → `bootstrap_fresh_deploy_test.rs`
- tenant_register → `tenant_register_test.rs:117-294`
- bootstrap S02-S04 → `bootstrap_test.rs:361-842`、`bootstrap_pg_test.rs:346-635`、`bootstrap_migration_recovery_test.rs:65-291`
- assign_user_roles → `user_roles_assign_test.rs:235-377`、`permission_changed_test.rs:288-560`
- outbox 归档锁 → `outbox_archive_test.rs:90-293`
- projection → `membership_projection_test.rs`、`welcome_consumer_test.rs`、`announcement_publish_test.rs`、`announcement_recipient_test.rs`、notification `pg_roundtrip_test.rs:200-348`
- prue publish → `pg_roundtrip_test.rs:149-263`（sqlite 臂 `menu_config_service_test.rs:15`）

## 5. 白名单：必须保留真实数据库测试（保护清单）

> 下表用例**永不迁 InMemory**。按服务分组；理由浓缩标注，完整证据见 §1-§3 与 §4 引用的行号。

### token-service

| 测试文件 | 保护用例 | 保护对象 |
|---|---|---|
| ensure_grants_atomicity_test.rs | mysql_/pg_ 全部 12 例 | ensure-grants 单事务 Check/Insert/Verify 回滚原子性 |
| service_jwt_grant_atomicity_test.rs | 全部 8 例 | 审计故障注入回滚 + 并发行锁串行化（只留一条 success 审计） |
| service_jwt_grant_admin_test.rs | system_managed 保护(:875)、三例 race(:1467,:1544,:1655,:1730)、fail-closed 两例(:1864,:1226)、full_crud_with_audit(:559) | system_managed SQL 级保护 + 唯一键并发兜底 |
| service_jwt_grant_test.rs | ensure 幂等/repair/idempotent(:362,:381,:411)、重启持久(:430)、rotation(:569)、system 保护(:590)、PK(:620) | 播种幂等 + 不复活 disabled（真实唯一约束） |
| bootstrap_token_admin_test.rs | lifecycle(:272)、duplicate(:808)、rotate 两例(:860,:916)、denied(:514)、audited(:593)、idempotent(:707)、db_unavailable(:472) | `#old` 宽限行事务 + owner 主键 + 审计同事务 |
| bootstrap_token_admin_pg_test.rs | 全部 4 例 | 同上 PG 臂 |
| bootstrap_v008_concurrency_test.rs | 全部 8 例 | V008 行锁 + parent-first 锁序 vs rotate 并发 |
| bootstrap_v008_concurrency_pg_test.rs | 全部 9 例 | 同上 PG 臂 |
| bootstrap_seed_config_test.rs | :225,:301,:355,:202,:102 | V008 存量数据转换 + 认证兜底读 |
| bootstrap_digest_auth_test.rs | 全部 4 例 | digest 存储认证链路 + rotate 宽限行 |
| mysql_grant_unique_test.rs / pg_grant_unique_test.rs | 全部（6+12 例） | V005 迁移恢复状态机（DDL/约束行为） |
| migration_marker_test.rs | :40 | 迁移 marker 状态机 |
| bootstrap_fresh_deploy_test.rs | 全部 5 例 | 启动播种 + conflict 上报（读真实 grant 表） |

### iam-service

| 测试文件 | 保护用例 | 保护对象 |
|---|---|---|
| bootstrap_migration_recovery_test.rs | 全部 5 例 | V011/V012 schema 状态感知恢复 |
| bootstrap_test.rs | 全部 11 例（:361-842） | S02 单事务 + 步骤持久化恢复 + 认领原子性 + rowcount 异常 |
| bootstrap_pg_test.rs | 全部 7 例 | 同上 PG 臂 |
| tenant_register_test.rs | :117,:167,:181,:294,:205 | 六表同事务 + slug 唯一错误码映射（23000/23505）+ V004 rescoping |
| user_roles_assign_test.rs | 全部 7 例 | FOR UPDATE + 全量替换事务内顺序（diff 事件先于破坏性写） |
| permission_changed_test.rs | 全部 10 例（核心 :445 rolls_back_on_pk_violation） | transactional outbox 核心断言：业务失败→事件也回滚 |
| outbox_archive_test.rs | 全部 8 例 | GET_LOCK/advisory lock + INSERT SELECT+DELETE 单事务 |
| pg_roundtrip_test.rs | :67,:117,:212,:352 | PG schema 幂等 + RETURNING/STRING_AGG/JSONB 方言保真 |

### notification-service

| 测试文件 | 保护用例 | 保护对象 |
|---|---|---|
| membership_projection_test.rs | 全部 8 例 | 乱序守卫（真库行锁）+ JSON/JSONB 方言 SQL + replace 事务 |
| welcome_consumer_test.rs | 全部 3 例 | 五表 + outbox 同事务 + 幂等标记 |
| announcement_publish_test.rs | 全部 6 例 | publish tx2 原子链（FOR UPDATE 守卫 + outbox） |
| announcement_recipient_test.rs | 全部 5 例 | 批量 INSERT IGNORE + 本地投影解析 |
| pg_roundtrip_test.rs | :200,:293,:348,:147 | PG 臂同批事务路径（$3::jsonb、ON CONFLICT） |

### prue_backend

| 测试文件 | 保护用例 | 保护对象 |
|---|---|---|
| pg_roundtrip_test.rs | :149,:224 | publish 原子切换（两 UPDATE 同事务）+ PG 臂 |

### 仓库级

| 测试文件 | 保护对象 |
|---|---|
| libs/common-event tests（outbox_repo / outbox_pg / enqueue_writes_trace_id / outbox_sql） | enqueue 同事务 + SKIP LOCKED 多 publisher 互斥 + 方言 SQL 文本断言（outbox_sql_test.rs:81-106） |

## 6. 边缘可议：与事务/锁/恢复无关的 DB 测试（InMemory 迁移候选）

- **token**：`oauth_client_test.rs` 全部 13 例；`auth_code/refresh_marker/revoke_test`（单键 CRUD，并发 consume 一例可议）；`pg_roundtrip_test` 纯数据往返 7 例；`client_credentials_test`、`integration_test`、`refresh_tenant_binding_test`。
- **file**（src 无事务，全部候选）：`query_files_test`(12)、`upload_hash_test`(5)、`tenant_isolation_test`(5)、`local_storage_test`、`models_test`、`error_codes_test`、`pg_roundtrip_test` 纯往返 3 例；**例外**：`pg_correctness_test` 保留 PG 版（SQL 侧租户谓词真实过滤）。
- **audit**（src 无事务）：`pg_roundtrip_test` 的幂等 upsert(:99) 与列形状(:148)——upsert 迁移需 InMemory 复刻语义；`login_risk_test`（Redis）、`models_test`（纯模型）。
- **iam**：`internal_users_test`(6)、`internal_membership_test`(7)（只读查询+鉴权）、`tenant_hardening_test`(2)、`permission_create_test:112`（单条 INSERT 往返）、`integration_test`（冒烟）。
- **notification**：`rest_handler_test` 已读/未读部分(:284-736)、`announcement_tenant_security_test` 大部分(:101-533)、`recipient_resolver_test`、`rate_limit_config_test`、`iam_client_test`（HTTP mock）。
- **prue**：`menu_config_service_test` 全部——注意已在 `sqlite::memory:` 真库上跑；迁 InMemory 需确认 ETag 乐观锁与软删版本语义有等价实现；`pg_roundtrip_test:263`（`:121` schema 幂等建议保留）。

## 7. 结论要点

真正的红线集中在四处：
(a) iam/token/notification 的「业务写 + 审计/事件 outbox 同事务」；
(b) token-service 的 FOR UPDATE 行锁串行化（grant admin、bootstrap token admin、V008 迁移锁序）；
(c) 三个迁移恢复状态机（token V002/V005/V008、iam V004/V011/V012、bootstrap 步骤持久化）；
(d) outbox 基础设施的 SKIP LOCKED 与归档 session 锁。

**file-service 与 audit-service 的 src 层没有多语句事务**，其 DB 测试基本属于迁移候选（仅需保留方言正确性抽样）。这两服务因此是测试提速的最大安全收益区；token/iam/notification 的白名单区较大，切片时必须绕行 §5 保护清单。
