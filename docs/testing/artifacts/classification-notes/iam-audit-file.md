# 分类调研原始报告 — iam-service / audit-service / file-service

> WP-0 静态代码分析产物（探索代理逐文件精读，2026-12-01）。
> 合并视图见 `docs/testing/WP-0-TEST-CLASSIFICATION.md`。

图例：`mysql-shared`=TEST_MYSQL_HOST 共享 MySQL；`tc-mysql`=testcontainers 回退；`pg`=TEST_PG_URL（未设则整文件 [skip] 放行）；`http-server`=进程内 axum Router + tower oneshot（不监听 TCP 端口）；`wiremock`=stub token-service；`in-memory-fake`=MemoryCache；`disk-io`=tempfile。

## 1. iam-service（tests/ 16 文件 + common/mod.rs）

| 文件 | 主层级 | 分类依据 | 用例数 | 特征标签 |
|---|---|---|---|---|
| common/mod.rs | — | fixture：spawn_mysql（共享库+ensure_schema / tc 回退）、spawn_redis、stub_token_service | - | mysql-shared, tc-mysql, redis, wiremock, runs-migrations, in-memory-fake |
| change_password_test.rs | L1 | 纯 DTO validator 校验，无任何 IO | 4 | 无 |
| swagger_test.rs | L1 | OpenAPI 文档序列化断言 | 2 | 无 |
| integration_test.rs | L1 | config 加载 + AppState 构造冒烟；connect_lazy 不真连 DB | 2 | in-memory-fake |
| outbox_archive_test.rs | L3 | 直接驱动 outbox_archive::run_once 验证搬运/GET_LOCK/purge，纯 SQL 行为，无 HTTP | 8 | mysql-shared, tc-mysql, runs-migrations, outbox |
| pg_roundtrip_test.rs | L3 | PG 数据层往返：ensure_schema 幂等、中文/bool/TIMESTAMPTZ 解码、STRING_AGG 格式 | 6 | pg, postgres, runs-migrations |
| bootstrap_migration_recovery_test.rs | L3 | ensure_schema 部分执行后重跑恢复（DDL 模拟中断），纯迁移逻辑 | 5 (3 mysql + 2 pg) | mysql-shared, tc-mysql, pg, runs-migrations |
| permission_create_test.rs | L3 | 驱动 PermissionService::create 验证 INSERT…RETURNING 在 MySQL 8.0 兼容性（SQL 目的），但起完整 AppState | 1 | mysql-shared, tc-mysql, runs-migrations, in-memory-fake |
| bootstrap_test.rs | L4 | HTTP oneshot + BootstrapService + wiremock token stub + MySQL，业务全流程 | 12 | mysql-shared, tc-mysql, http-server, wiremock, runs-migrations, in-memory-fake |
| bootstrap_pg_test.rs | L4 | PG 上同一 bootstrap 业务行为（router + wiremock + 每用例新建 PG 库） | 7 | pg, postgres, wiremock, http-server, runs-migrations |
| internal_membership_test.rs | L4 | /iam/internal/membership-bootstrap：service-jwt 认证 + HTTP + seed SQL 断言 | 7 | mysql-shared, tc-mysql, http-server, in-memory-fake, runs-migrations |
| internal_users_test.rs | L4 | /iam/internal/users/by-{role,dept}：认证 + 租户隔离 HTTP 路径 | 6 | 同上 |
| permission_changed_test.rs | L4 | 服务层事件外排（outbox 行）+ Redis perm_epoch 副作用 + wiremock 登录链路 | 10 | mysql-shared, tc-mysql, redis, wiremock, in-memory-fake, outbox, runs-migrations |
| user_roles_assign_test.rs | L4 | RoleService::assign_user_roles：outbox 行 + Redis epoch 断言 | 7 | 同上 |
| tenant_register_test.rs | L4 | TenantService::register 业务事务 + outbox iam.tenant.created 断言（无 HTTP 但多模块协作） | 5 | mysql-shared, tc-mysql, outbox, runs-migrations, in-memory-fake |
| tenant_isolation_test.rs | L4 | HTTP 路径跨租户隔离（roles/orgs/users），wiremock + 临时私钥文件 | 4 | mysql-shared, tc-mysql, http-server, wiremock, disk-io, in-memory-fake, runs-migrations |
| tenant_hardening_test.rs | L4 | tid 强制/cross_tenant/TenantScope；用例1为纯 JWT 解析(L1)，用例2起 MySQL+wiremock 全链路 | 2 | mysql-shared, tc-mysql, wiremock, in-memory-fake, runs-migrations |

### src/ 内嵌单测（全部 L1）

config.rs 13（yaml/env/fail-fast/seed 竞态，4 例 tempfile 属必要）、bootstrap/mod.rs 3、bootstrap/steps.rs 3、bootstrap/token_steps.rs 4、bootstrap/admin_steps.rs 5、bootstrap/executor.rs 3、bin/reset-password.rs 4、routes/internal_migration_state.rs 1。合计 36，100% L1。

### 特别识别（iam）

- ①：`tenant_hardening_test.rs::cross_tenant_and_get_claims` 为验 login/TenantScope 逻辑起 MySQL+wiremock；`permission_create_test.rs` 为 1 个 create 断言构造完整 AppState（大半死重）。
- ②：无严格命中（pg_roundtrip/bootstrap_migration_recovery 不起 router；bootstrap_pg 起 router 因测业务行为）。
- ③：`tenant_isolation_test.rs` 每用例把 RSA 私钥写 NamedTempFile（config 要求文件路径，半必要）。
- ④⑤：普遍——13 个文件每用例各自 `spawn_mysql()` → 每用例 CREATE DATABASE + 完整 ensure_schema（V001~V012 全套）；PG 侧同样。MySQL 侧约 74 用例 × 全量迁移。
- ⑥：`permission_create_test.rs`（L3 目的、L4 脚手架）；tenant_hardening 用例2 纯逻辑混在重型链路。

## 2. audit-service（tests/ 3 文件）

| 文件 | 主层级 | 分类依据 | 用例数 | 特征标签 |
|---|---|---|---|---|
| models_test.rs | L1 | 查询 DTO 默认值断言 | 1 | 无 |
| pg_roundtrip_test.rs | L3 | 直调 consumer::persist 验证 ON CONFLICT 幂等、JSON/TIMESTAMPTZ 往返、V001 列形态；无 HTTP/MQ | 3 | pg, postgres, runs-migrations |
| login_risk_test.rs | L4 | 起真实 RabbitMQ+Redis 容器跑 risk::run consumer，发布 5 条事件轮询 Redis 计数 | 1 | rabbitmq, redis, tc 容器 |

src/ 内嵌：risk.rs 1、models/retention.rs 2、routes/migration_state.rs 1，共 4，全 L1。

特别识别：④⑤ 每用例新建 PG 库 + ensure_schema（3 例）；`login_risk_test.rs` 单用例起 2 容器（RabbitMQ 10-30s）+ 固定 sleep(2s) + 40×250ms 轮询——wall-time 占 audit 测试九成以上；纯阈值逻辑已在 risk.rs L1 覆盖。

## 3. file-service（tests/ 8 文件 + common/mod.rs）

| 文件 | 主层级 | 分类依据 | 用例数 | 特征标签 |
|---|---|---|---|---|
| common/mod.rs | — | spawn_mysql（共享/tc）+ 每次生成 TempDir LocalStorage | - | mysql-shared, tc-mysql, disk-io, runs-migrations |
| error_codes_test.rs | L1 | 错误码映射纯函数 | 5 | 无 |
| models_test.rs | L1 | DTO 序列化/枚举严格性 | 7 | 无 |
| local_storage_test.rs | L1 | LocalStorage delete 幂等；真写 tempdir（适配器本体即磁盘，必要 IO） | 1 | disk-io |
| pg_roundtrip_test.rs | L3 | PG 数据层：迁移→写→读→类型逐一校验 | 6 | pg, postgres, runs-migrations |
| pg_correctness_test.rs | L4 | 直调 FileService 在 PG 验业务修复（CrossTenant 拒绝/过滤进 SQL/COUNT 一致/SHA-256）——服务+DB+存储多模块，无 HTTP | 3 | pg, postgres, disk-io, runs-migrations |
| query_files_test.rs | L4 | HTTP /file/list 过滤与分页 total（真实 MySQL）；后 3 例走 service 层 | 12 | mysql-shared, tc-mysql, http-server, disk-io, runs-migrations |
| tenant_isolation_test.rs | L4 | HTTP 跨租户读/删/传隔离 + service-jwt 强制 + user-jwt 401 | 5 | 同上 |
| upload_hash_test.rs | L4 | HTTP multipart 上传 SHA-256 持久化 + 失败不留记录 | 5 | 同上（+真实文件写入存储） |

src/ 内嵌：routes/migration_state.rs 1，共 1，L1。

特别识别：②——`query_files_test.rs` 后 3 例 service 层分页语义测试 setup 仍 build 完整 router（轻度过重）；③——tests/common 为每个用例（含只 seed 行不碰存储的）创建 TempDir LocalStorage（无谓磁盘目录）；④⑤ 与 iam 同构（MySQL 22 用例 × 每用例建库+迁移+tempdir；PG 9 用例同构）；`pg_correctness_test.rs:66` 用 std::mem::forget 泄漏 tempdir 保活（资源管理瑕疵）。

## 汇总

| 服务 | tests/ 文件数 (L1/L2/L3/L4/L5) | tests/ 用例数 | src 内嵌 (全 L1) | 总用例 |
|---|---|---|---|---|
| iam-service | 16 = 3/0/4/9/0 | 88（13 例 PG 侧无 TEST_PG_URL 静默 skip） | 36 | ~124 |
| audit-service | 3 = 1/0/1/1/0 | 5（3 例条件 skip） | 4 | ~9 |
| file-service | 8 = 3/0/1/4/0 | 44（9 例条件 skip） | 1 | ~45 |

结构性观察：**L2 完全缺席**——三服务无任何 mock/内存存储型业务逻辑测试；除 MemoryCache/lazy pool 外，业务行为验证全压在真实 MySQL/Redis/RabbitMQ 上。L5 不存在。

瓶颈候选（按代价排序）：
1. iam 每用例 CREATE DATABASE + 全量 ensure_schema（约 74 MySQL 用例 + 15 PG 用例；tc 回退模式每用例一个容器）
2. file-service 同构（31 MySQL 用例 × 建库+迁移+tempdir）
3. iam permission_changed / user_roles_assign（17 用例各加 Redis + wiremock + 随机 prefix）
4. audit login_risk（单用例 RabbitMQ+Redis 双容器 + sleep，占 audit 九成）
5. outbox_archive_test（全局互斥锁串行 + 2500 行 bulk insert）
6. PG 套件静默 skip 的隐性覆盖缺口（CI 不设 TEST_PG_URL 时约 28 用例不执行）
