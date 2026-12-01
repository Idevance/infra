# P0-3 SQL 方言特性风险扫描

**状态：SURVEY DRAFT（P0 只读调查产物）**
**核对基线：** research/wp1c-03-stage-a-oauth-client-assessment HEAD（= github/main `bd5722f8` + docs）
**调查日期：** 2026-12-02

## 0. 方言矩阵与判定分档

- 6 个服务均为 MySQL + PostgreSQL 双方言（`#[cfg(feature)]` 双臂 SQL）；`prue_backend` 另有 SQLite（三方言，default = mysql+sqlite）。
- 占位符统一写 MySQL 风格 `?`，经 `libs/common-db/src/sql.rs` 的 `render` 在 PG/SQLite 侧改写为 `$N`（构造期校验 bind 个数，`sql.rs:13-16,87`）。
- 判定分档：**A** = InMemory 可等价模拟；**B** = 需真实 SQL Contract（双方言）；**C** = 只能真库验证。

## 1. SELECT ... FOR UPDATE（行锁）—— 全部 C

| 位置 | 判定 | 说明 |
|---|---|---|
| token `src/db.rs:266,292` | C | V008 摘要迁移：事务内按 BTreeSet 锁序逐行 FOR UPDATE + 条件 UPDATE（锁序/死锁只能真库验证） |
| token `src/models/bootstrap_token.rs:743` | C | `lock_by_owner`：owner 主键锁 |
| token `src/models/service_jwt_grant.rs:448` | C | `(owner, audience)` 复合键 FOR UPDATE，闭合先查后改窗口 |
| notification `src/db.rs:708,745,802,823` | C | QueryBuilder 动态拼 FOR UPDATE（publish status guard + lock_announcement_header） |
| notification `src/db.rs:857,895,954,987,1037,1075` | C | membership projection 三事件处理器，双方言各 FOR UPDATE |
| iam `src/service/role_svc.rs:538,616` | C | QueryBuilder 追加 `AND deleted_at IS NULL FOR UPDATE` |
| libs/common-event `src/outbox.rs:148` | C | `claim_batch`：`LIMIT ? ... FOR UPDATE SKIP LOCKED`（多 publisher 副本互斥） |
| libs/common-db `src/lib.rs:152-156` | C | 默认隔离级别 MySQL RR / PG RC 不同，行级串行化靠 FOR UPDATE |

行锁、锁等待、死锁、SKIP LOCKED 互斥均不可模拟 → 所在方法必须真库验证。

## 2. JSON / JSONB 列绑定 —— B

| 位置 | 说明 |
|---|---|
| token `models/oauth_client.rs:2,9,10`（写路径 `service/oauth_client_svc.rs:98-99,271-272`） | `sqlx::types::Json<Vec<String>>` 绑定 permissions/grant_types |
| token `migrations/mysql/V001:8-9` vs `postgres/V001:22-23` | MySQL JSON vs PG JSONB；PG 头注释 `:9-12`：sqlx Json 按 JSONB 绑定，列声明 JSON 报 42804 |
| notification `migrations/mysql/V001:66`、`V003:15` vs `postgres/V001:101`、`V003:21` | envelope_json / role_ids 同款 JSON→JSONB 处置（V001:94-95 注释引 42804） |
| audit `migrations/mysql/V001:62` vs `postgres/V001:90` | ⚠️ 例外：audit PG 侧保持 **JSON**（非 JSONB），消费端 PG SQL 必须显式 `?::json` cast（`consumer.rs:43`） |
| iam `migrations/mysql/V001:145`、`V002:15`、`V011:23` vs `postgres/V011:17` | outbox envelope_json / bootstrap steps JSON→JSONB |
| prue `src/service/menu_config_svc.rs:50-57,89-96` | 三方言 json 取值：MySQL `CAST(... AS CHAR)` / PG `::text` / SQLite 原样 TEXT；PG 写入需 `$n::json` |
| prue `migrations/sqlite/V001:8` | SQLite json 即 TEXT，无绑定差异（A） |

## 3. JSON 修改函数（已知分歧）—— C

| 位置 | 说明 |
|---|---|
| notification `src/db.rs:867-887`（MySQL）vs `:906-926`（PG） | 追加：`JSON_ARRAY_APPEND(role_ids,'$',?)` / `JSON_ARRAY(?)` vs `role_ids \|\| to_jsonb($1::text)` / `jsonb_build_array($3)` |
| notification `src/db.rs:966-980`（MySQL）vs `:999-1011`（PG） | **V003 实证分歧**：MySQL `JSON_REMOVE(role_ids, JSON_UNQUOTE(JSON_SEARCH(role_ids,'one',?)))` 只删**首个**匹配；PG `role_ids - $1::text` 删**全部**同名元素。`:1000-1001` 注释明示「语义差异（US-6 记录）……业务可接受」。InMemory 实现任一侧均无法暴露另一侧 → 只能真库双方言验证 |

## 4. ON UPDATE CURRENT_TIMESTAMP —— C

| 位置 | 说明 |
|---|---|
| token `migrations/mysql/V001:14`（token_oauth_clients）、`V003:18`、`V004:16` | MySQL 列级自动刷新 |
| iam `migrations/mysql/V011:28` | `DATETIME(6) ... ON UPDATE CURRENT_TIMESTAMP(6)`（PG 侧 `postgres/V011:3-4` 删除） |
| prue `migrations/mysql/V001:14` | PG 侧 `postgres/V001:7` 注释确认删除 |
| token `src/service/oauth_client_svc.rs:273-288` | **已缓解实证**：update 显式写 `updated_at = ?`；但任何漏写 updated_at 的 UPDATE 在 MySQL 静默刷新、PG 不变——只能真库暴露 |
| token `src/db.rs:636-658`、notification `src/db.rs:1461-1482` | 双方各有 PG 迁移静态断言：禁残留该子句（A 级防线） |

## 5. INSERT ... RETURNING / LAST_INSERT_ID —— B

| 位置 | 说明 |
|---|---|
| notification `src/db.rs:242-270`（`:259 last_insert_id()`）vs `:275-303`（`:280 RETURNING id`） | 同事务 INSERT + LAST_INSERT_ID 必须同连接；PG 无对应物 |
| notification `service/announcement_service.rs:111-136` vs `:177-199` | 同上双臂 |
| iam `service/tenant_svc.rs:48-49` vs `:124-131` | tenant 自增 id 双臂 |
| iam `service/bootstrap/executor.rs:46-69`（`:58` / `:68`） | 注释明示方言分支原因 |
| iam `tests/permission_create_test.rs:2,129` | **专测实证**：MySQL 8.0 不支持 INSERT...RETURNING（曾误用，头部注释点名）；现 `permission_svc.rs:54-112` 已改 INSERT + 同事务回读 |
| iam `tests/pg_roundtrip_test.rs:114-123` | PG RETURNING id 往返专测 |

**结论**：新 Store 若统一 SQL 文本，取自增 id 必须保留方言分支。

## 6. 数据库时钟依赖（约 60+ 处）—— 谓词 B / 写入值与精度 C

- **谓词**（`expires_at > NOW()` 类，InMemory 可用应用时钟等价模拟）：token `store/mysql.rs:48,74,105-106`、`models/bootstrap_token.rs:210,224,568`、`models/service_jwt_grant.rs:178`；notification `src/db.rs:117,246,280,400,518,524,559,568,612,1256,1334,1356`；audit `consumer.rs:38,44`。
- **写入值**（`VALUES(...,NOW())` / `updated_at = NOW()`，C：会话时区决定实际值）：iam `auth_svc.rs:125,229,333,365,410,455,485,520`、`org_svc.rs:91,253,273,331,375,448,482`、`role_svc.rs:50,193,300,413`、`permission_svc.rs:61,90`、`bin/reset-password.rs:99,105`；notification 同上 + `service/announcement_service.rs:129,149,199,218`。
- **精度/时区分歧**（C）：iam `user_roles.rs:36-42` PG `NOW()` → `CURRENT_TIMESTAMP(3)`；iam `bootstrap/executor.rs:54` `NOW(6)` 微秒精度（MySQL 专有）；token `db.rs:449-461` 连接强制 UTC session；prue `menu_config_svc.rs:73-80` **三方言三个时钟语义**（MySQL NOW() 本地时区 / PG now() UTC / SQLite CURRENT_TIMESTAMP）；libs/common-db `dialect/mod.rs:42-48` `now_expr()` 三方言本就不同。
- **新发现（C）**：audit `models/retention.rs:126-131` `cleanup_sql` 把 naive 时间按字符串**拼接**进 `DELETE ... WHERE created_at < '{}'`——PG TIMESTAMPTZ 与无时区字面量比较取决于会话 TimeZone，双方言结果可不同且绕过 bind。对照组：`services/cleanup.rs:84,135` 正常 bind 写法。

## 7. LIKE / ESCAPE / collation —— B

| 位置 | 说明 |
|---|---|
| file `src/store/sql.rs:36-43` | `filename LIKE` + bind `%{filename}%`，**无 ESCAPE 子句**，`%`/`_` 由默认转义符 `\` 处理（`in_memory.rs:20-21` 注释：MySQL 默认 NO_BACKSLASH_ESCAPES 关闭时与 PG 一致） |
| file `tests/file_metadata_store_contract_test.rs:338-346` | **契约明示**：MySQL `*_ai_ci` LIKE 大小写不敏感、PG 与 InMemory 敏感 → case 断言被排除出 store contract（documented dialect gap）；LIKE_CASES 以 PG16 实测为准（inmemory test `:418-430`） |
| file `tests/pg_correctness_test.rs:209` | PG 真库大小写敏感验证点 |
| iam `service/user_svc.rs:319,323,517,521`、`role_svc.rs:94,98`、`permission_svc.rs:143,154,165` | `format!("%{}%", keyword)` 直接拼 pattern、无转义：用户输入 `%`/`_` 会注入通配符；大小写随列 collation |
| token `service/oauth_client_svc.rs:207-209,219-223,234-238` | 同款无转义 |
| token `models/bootstrap_token.rs:564-568` | 字面量 `owner LIKE '%#old'`（`#` 非通配符，双方言一致） |
| collation 定义：file `migrations/mysql/V001:18,32`；notification `V001:17,24,32,40,49,58,72`、`V003:20`；audit `V001:17,34,50,66`（`utf8mb4_unicode_ci`）；iam `V003:11` | **已知分歧**：ai_ci/unicode_ci 大小写不敏感 vs PG 敏感；且唯一索引比较同样受影响（大小写变体在 MySQL 撞唯一键、PG 不撞） |

## 8. 多语句事务（定位统计，细节归 P0-4）

| 位置 | 内容 |
|---|---|
| token `src/db.rs:256-312` | 批量 FOR UPDATE + 多条 UPDATE（C） |
| token `routes/bootstrap_token_admin.rs:236-271,291-330,359-412,430-476` | FOR UPDATE 锁行 → 条件 UPDATE/DELETE → 审计 INSERT（C） |
| token `routes/service_jwt_grant_admin.rs:232-270,295-371,391-458` | 同上（C） |
| token `routes/internal_bootstrap.rs:177-189` | ensure grants 多条 INSERT（B） |
| notification `src/db.rs:242-303,641-649,703-774,796-826,855-928,952-1012,1035-1107,1129-1173` | create + outbox / FOR UPDATE + 写投影（C） |
| notification `service/announcement_service.rs:111-122,177-190,195-240` | INSERT 公告 + INSERT IGNORE 送达（B/C） |
| iam `service/role_svc.rs:184-220,224-261,298-367,406-456,533-556,612-683` | INSERT role + 批量 role_permissions / FOR UPDATE + 关联删改（C） |
| iam `service/permission_svc.rs:58-81,87-110` | INSERT + 同事务回读（B） |
| iam `service/org_svc.rs:329-367+,448-482` | 级联软删 + user_org_units 写入（C） |
| iam `service/bootstrap/executor.rs:50-62` | INSERT + LAST_INSERT_ID 同事务（B） |
| prue `service/menu_config_svc.rs:241-255,260-274,277-289` | publish/下线多列 UPDATE（B） |
| libs/common-event `src/outbox.rs:290` | claim_batch 事务内持锁（C） |
| audit / file | 未发现 begin/commit（audit `consumer.rs:128` persist 单条无事务 INSERT） |

## 9. Upsert（INSERT IGNORE / ON DUPLICATE KEY / ON CONFLICT）—— B

| 位置 | 说明 |
|---|---|
| audit `consumer.rs:31-38`（MySQL）vs `:40-45`（PG） | `ON DUPLICATE KEY UPDATE received_at=...` vs `ON CONFLICT (event_id) DO UPDATE` + `?::json`；依赖 uk_audit_events_event_id |
| notification `src/db.rs:516-528,554-566,1319-1358` | `INSERT IGNORE` vs `ON CONFLICT DO NOTHING`（含批量 deliveries QueryBuilder `:1330` vs `:1358`） |
| notification `service/announcement_service.rs:116,148,179-184,218` | `ON DUPLICATE KEY UPDATE event_id = event_id`（空更新占位）vs `ON CONFLICT DO NOTHING`（`:180` 语义等价性注释） |
| libs/common-event `src/outbox.rs:10,117-133` | **outbox enqueue**：MySQL `ON DUPLICATE KEY UPDATE id = id` vs PG `ON CONFLICT (event_id) DO NOTHING`（`:121-122` 注释：避免 DO UPDATE 的 WAL/行版本膨胀） |
| token `src/db.rs:555-556`、`models/bootstrap_token.rs:523-524`、`service/revoke_svc.rs:23`、`service/refresh_svc.rs:23` | **反向决策实证**：token 全面放弃 upsert，改「裸 INSERT + 吞重复键」或「先查后写」 |
| 迁移 seed：iam `V003:15,29`、`V004:45`、`V005:7,9,13`、`V007:20,29`；notification `V001:81` | 迁移脚本内幂等 seed 双方言对 |
| notification `src/db.rs:1466-1475` | PG 迁移静态断言禁 INSERT IGNORE / ON DUPLICATE KEY（A 级防线） |

语义风险：`affected rows` 计数两侧不同；`DO NOTHING` vs `DO UPDATE` 行版本/WAL 差异不可 InMemory 化。MySQL `affected=0`（值未变 UPDATE）曾致 404 误判（token `routes/bootstrap_token_admin.rs:346-347`，B）。

## 10. 列类型差异 —— B/C

- **AUTO_INCREMENT**：audit PG 侧 `GENERATED BY DEFAULT AS IDENTITY`（`postgres/V001:7,14`，注释明示必须 BY DEFAULT 才允许显式插 id）；token PG 侧 BIGSERIAL（`postgres/V006:4`、`V007:4`）。B。
- **TINYINT(1) → BOOLEAN**（PG）/ **INTEGER**（SQLite）：file `mysql/V001:11`、audit `mysql/V001:24`、notification `mysql/V001:10-11`；prue bind 层结论 `menu_config_svc.rs:130`。B。
- **DATETIME → TIMESTAMPTZ**（**不是** TIMESTAMP）：file `postgres/V001:4,24-26,40,42`；DATETIME 无时区 vs TIMESTAMPTZ 偏移问题（token `db.rs:449`）。C。
- **精度**：iam `mysql/V011:28` `DATETIME(6)` vs `postgres/V003:40,64`、`V005:21`、`V007:31` `TIMESTAMP(3)`；role_svc `:233,430` 注释「TIMESTAMPTZ(3) 语义等价」。C。
- **BIGINT UNSIGNED → i64 绑定**：notification `mysql/V001:5` → `V004:9-13` 去 UNSIGNED；iam `V003:4` → `V009:11-19`；bind 统一有符号（iam `models/user.rs:9` 等）。B。
- **SQLite TEXT 时间戳**（秒精度）：prue `sqlite/V001:16-19`。C。

## 11. 其他分歧点

| 位置 | 判定 | 说明 |
|---|---|---|
| libs/common-db `src/lib.rs:152-153` | C | 默认隔离级别 MySQL RR / PG RC |
| iam `routes/internal_membership.rs:51,95,123` | B | GROUP_CONCAT vs STRING_AGG（输出格式已对齐：逗号无空格） |
| libs/common-db `dialect/mod.rs:50-53`、`pg.rs:26,71` | A | 标识符转义与保留字表已抽象，InMemory 可复用 |
| prue `src/db.rs:3-4,17-24` | B/C | 三方言迁移初始化 + marker 探测（information_schema / sqlite_master / current_schema()） |
| token `db.rs:636-662`、notification `db.rs:1461-1494` | A | PG 迁移静态断言（禁 MySQL 专有语法 + 必含 TIMESTAMPTZ/JSONB） |
| libs/common-db `test_kit/sqlite_fixture.rs` | A | 已有 SQLite 测试夹具，可直接扩展 |

## 12. 分歧点清单（任务指定项验证结果）

1. **notification V003 JSON 删除语义分歧 — 已实证**（`db.rs:966-980` vs `:999-1011`，`:1000-1001` 注释自认）：MySQL 只删首个 vs PG 删全部。C。
2. **ai_ci vs PG 敏感 — 已实证**：影响 file LIKE（contract `:338-346` 明示豁免 case）、iam 四处搜索（`user_svc:323,521` / `role_svc:98` / `permission_svc:154,165`）、token oauth_client 列表（`oauth_client_svc:219-238`）及**全部唯一索引比较**。B。
3. **file LIKE 转义 — 已实证**（`sql.rs:41-42` 无 ESCAPE；`\` 默认转义符双方言一致；InMemory DP + PG16 实测用例集 `:418-430`）。B。
4. **token_oauth_clients ON UPDATE CURRENT_TIMESTAMP — 已实证**（`mysql/V001:14`；PG 应用层显式写 `oauth_client_svc:273-288`；残余风险 = 漏写时双方言静默分歧）。C。
5. **INSERT...RETURNING MySQL 8.0 兼容性 — 已实证**（`permission_create_test.rs:2,129` 专测；现仍用 RETURNING 的点：`tenant_svc:131`、`bootstrap/executor:68`、notification `db.rs:280`、`announcement_service:199`，均 MySQL 臂配对）。B。
6. **本轮新发现**：(a) audit retention 字符串拼时间字面量，PG TIMESTAMPTZ 比较受会话时区影响（`models/retention.rs:126-131`，C）；(b) MySQL affected=0 曾致 404 误判（`bootstrap_token_admin.rs:346-347`，B）；(c) prue 三方言三个时钟时区语义（`menu_config_svc.rs:73-80`，C）；(d) audit PG JSON 列需显式 `?::json` cast，而 token/notification 用 JSONB 规避（`consumer.rs:43`，B）。

## 13. 对 Store 抽象的总体含义

- **A**（普通 CRUD、简单 WHERE、静态断言、方言工具函数）：InMemory 等价承担。
- **B**（LIKE 通配/转义、唯一约束、upsert、RETURNING/自增、JSON 绑定类型、GROUP_CONCAT）：必须双方言真库 Contract——token/file 既有 contract+inmemory 双轨即该模式。
- **C**（FOR UPDATE/SKIP LOCKED、隔离级别、ON UPDATE CURRENT_TIMESTAMP、时钟时区/精度、JSON 删除语义分歧、DATETIME 偏移、retention 字面量时间）：InMemory 一律不可模拟，只能真库验证 → 进 P0-4 白名单。
