# WP-0 全仓测试 L1-L5 分类

> **静态代码分析结果**（4 路并行代码精读，逐文件逐用例）+ **实际测量验证**（每 target 执行数据回填分层）。
> 方法论：逐文件打开阅读测试代码与依赖（禁止仅凭文件名分类）；每个 target 确定唯一主层级；
> 使用 SQLite ≠ L3、使用 Mock ≠ L2，以**测试目标**为准。
> 逐文件依据明细（4 份原始报告）：`artifacts/classification-notes/{libs,token-api-gateway,iam-audit-file,ntf-prue-sdk-nonrust}.md`。

## 1. 分层定义与总量（实测聚合）

| 层 | 定义 | targets（默认臂） | 用例（通过/失败/忽略） | pass1 墙钟 | PG 臂补充 |
|---|---|---:|---|---:|---|
| L1 Pure Unit | 纯函数/领域逻辑/校验，不碰 DB·网络·磁盘（lib/bin 内嵌并入此层） | 95 | 573 通过 + 2 忽略 | 452.3 s | 4 targets / 56 用例 |
| L2 Mocked Logic | Mock/Fake/内存存储承载的业务逻辑 | 9 | 42 通过 | 22.1 s | — |
| L3 Persistence | Repository/Store/SQL/事务/映射/Migration 本身 | 34 | 111 通过 + 4 失败† + 1 忽略 | 261.1 s | 15 targets / 98 用例 |
| L4 Integration | 多模块/HTTP/消息/认证/外部服务 | 56 | 370 通过 + 10 失败† | 543.3 s | 6 targets / 60 用例 |
| L5 E2E/System | 完整系统/跨服务/部署链路（cargo 侧） | 0 | 0 | — | — |
| （体系外） | tests/e2e vitest+YAML | 1 runner | ≈245 用例 | 未执行（§5） | — |

† 14 个失败用例全部为环境不可用归因，非测试缺陷：testcontainers 本机不可用（OS 53）→ `digua_common_event` 6 targets 12 例 + `audit_service/login_risk_test` 1 例；死 target `provider_test`（cargo 拒编，无用例结果）。3 忽略 = api-gateway rate_limit 的 2 例 `#[ignore]` + notification 需外部库的 1 例 `#[ignore]`。

**核对**：L1 573 + L2 42 + L3 111 + L4 370 = 1096 通过（默认臂实测）。发现清单 1130 与执行口径的差异 = doc 10（未执行）+ 失败/忽略 17 + 若干零用例空 target（PG/feature 门控空壳与 dump bins 无用例可计）。

## 2. L1 — Pure Unit（aggregate: 95 targets，573 用例；以下列代表性成员）

构成：**全部 30 个 lib targets + 19 个 bin targets 内嵌测试**（内嵌测试整体 L1 为主），加 46 个纯逻辑集成测试 target（libs 27 + services 19）。

关键成员（用例数）：
- token_service 内嵌 130（keystore 41†、bootstrap_token 28、config 24、refresh 10†、db.rs MIGRATIONS 静态契约 7、grant model 6、jwks 3、admin 3、secret 2、audit 2、杂 4）＋ swagger/issuer tests 12
- api_gateway 内嵌 35（config 10、template 7、middleware 5、perm_epoch 7、main 3、杂 3）＋ 6 个纯逻辑 test 文件 41（blacklist_key 4、middleware 8、template 8、rate_limit 5、routes_loader 6、jwt 7）
- notification 内嵌 66（main redact_url 10、config 14、db MIGRATIONS 检查 8、bin 内嵌 38†、杂 4）＋ resolver/limit 4
- iam 内嵌 36 + 3 文件 8；file 14；audit 5；prue 13；common_db 纯函数 45+；各 libs 纯逻辑约 90；SDK classify_status 5
- bin 内嵌：notification bin 38、api_gateway bin 3、iam bins 8（易被"unit"口径漏计的部分）

† crypto-heavy 标记：keystore.rs（41×RSA-2048 生成 + tempfile 落盘）、refresh.rs（10×RSA）、issuer_test（10×RSA）、api-gateway jwt_test（8×RSA）。RSA-2048 生成在 debug 下约 1-3s/次（根因：workspace 无 `[profile.dev]` 优化，num-bigint-dig 纯 Rust 走 -O0；2026-11 已对 `num-bigint-dig` 单独 opt-level=3 缓解），是 L1 层最大的单点成本。

## 3. L2 — Mocked Logic（9 targets，42 用例）

| target | 用例 | 载体 |
|---|---:|---|
| common_cache/blacklist_service_test | 11 | MemoryCache + FailingCache + 注入时钟（零 sleep） |
| common_cache/tiered_cache_test | 5 | MockRemoteCache |
| common_log/audit_test | 3 | 无端点缓冲（**零断言**，名不副实，§6） |
| api_gateway/integration_test | 6 | 文件内自造 fake Router（**真实网关装配零覆盖**，§6） |
| notification/iam_client_test | 3 | wiremock + 内存 JWKS |
| prue_backend/menu_config_service_test | 6 | **sqlite::memory:** 真实 SQL（L2 偏 L3 边界，双方言正确姿势的正面样板） |
| http_client cache/client/sdk_base | 8 | MockTransport/CountingTransport |

结构性事实：**8 个服务中 6 个服务的业务逻辑测试 L2 完全缺席**（token/iam/audit/file/notification/prue 的业务断言全部压在真实 MySQL 上）。这是 WP-1 改造的最大空间。

## 4. L3 — Persistence（34 targets，默认臂 111 用例 + PG 臂 98 用例）

- libs DB 层：dbpool 10、pg_migration 4、pg_test 7、query_macro 10、sqlite_fixture、outbox_pg 4、outbox_repo 2、perm_epoch 1、enqueue_writes 1
- token SQL 语义：oauth_client 13、revoke 4、refresh_marker 3、auth_code 5、migration_marker 1、grant_unique 6+12(PG)、seed_config 8、pg_roundtrip 9、v008 行锁 8+9(PG)
- iam：outbox_archive 8、pg_roundtrip 6、bootstrap_migration_recovery 5、permission_create 1
- ntf：publish 7、recipient 5、membership 8、tenant_security 9、welcome 3、pg 9
- audit/file/prue：pg_roundtrip 3/6/4、file pg_correctness 3

正面样板：`pg_roundtrip_test` 系列（纯 SQL 直调、不起 app）——SQL CRUD 验证本不需要完整应用。

## 5. L4 — Integration（56 targets，默认臂 370 用例 + PG 臂 60 用例）

- token 17 文件（≈180）：grant/管理面/bootstrap/web/atomicity/refresh_tenant（本地 mock IAM server）
- iam 9 文件（76）：bootstrap 12+7、internal 13、permission/outbox 副作用 17、tenant 隔离/注册 11
- file 4 文件（22）：query 12、isolation 5、upload 5
- notification rest_handler 17（真实 router + oneshot + **手写 RESP2 假 Redis**（127.0.0.1:0 故障注入）+ 双方言）
- libs 13 文件（≈60）：verify_aud、provider、consul registration、shared_redis、consumer_redelivery、ephemeral、rabbit_integration、health、resilient×2、service_jwt、access_log、extractor
- gateway 4 文件（13）+ SDK wiremock/真 TCP 6 文件（65）
- audit login_risk 1（RabbitMQ+Redis 双容器 + 固定 sleep——单用例占 audit 层九成耗时）

## 6. 分类过程中发现的结构性问题（WP-1 输入，均已代码实证）

1. **L2 缺席**（§3）——业务逻辑测试直接依赖 SQL/SQLite/Migration（违背"业务逻辑测试不应直接依赖 SQL"原则）。
2. **每用例一次全新建库 + 全量迁移**：token 全部 MySQL 文件（每用例 `spawn_mysql()` → V001-V008 全链）、iam（13/16 文件，V001-V012）、file、ntf 同构。全默认臂一轮 ≈ **500+ 次 MySQL 迁移链执行**。共享 MySQL 省掉了容器启动但没省迁移。libs 的 testcontainers 类则是每测全新容器（outbox_repo/rabbit_integration/ephemeral/perm_epoch），vs `consumer_redelivery` 的 OnceCell 共享（正面样板）。
3. **劣化/失真用例**：common-ratelimit lib.rs 内嵌计数测试（同义反复，未触达限流逻辑）；common-log audit_test 3 用例零断言；api-gateway integration_test 测的是自造 fake 而非真实 `create_app`（假阴性风险）。
4. **非必要磁盘 I/O**：file tests/common 每用例 TempDir LocalStorage（含不碰存储的用例）；iam tenant_isolation 每用例写 RSA 私钥 tempfile；token digest/seed_config 2-3 例可用 seed_pairs 免落盘。
5. **固定 sleep**：revoke/auth_code/blacklist 各 2s TTL sleep；resilience 400ms；login_risk 2s + 40×250ms 轮询。注入时钟（blacklist 的 NowMsFn）已是正面样板，未推广。
6. **PG 臂静默 skip 隐患**：约 40 个用例依赖 `TEST_PG_URL`/`REDIS_URL`，CI 不设时 `[skip]` 通过——本地绿不代表 PG 语义验证过。本次实测已用共享 PG（5434）全量执行，PG 臂 214 用例全绿。

## 7. UNCLASSIFIED

无。194 targets 全部获得主层级（1 个死 target `provider_test` 按 L4 归类但标注不可编译；43 个零用例空 target 按 lib/bin 归 L1，用例数 0）。

## 8. 非 Rust 体系分层（口径说明）

- JS/TS：node:test/vitest 全部为纯逻辑+注入（fakeFetch/node:test tmpdir），≈L1/L2，227 用例可执行 + 7 用例因 fixture 缺失不可执行（见 INVENTORY §5）。
- Java：JUnit 5 + MockWebServer/内存构造，35 用例，≈L2。
- E2E：vitest+YAML 14 suite ≈245 用例 = L5；k6 load = L5 性能（无 CI）。
