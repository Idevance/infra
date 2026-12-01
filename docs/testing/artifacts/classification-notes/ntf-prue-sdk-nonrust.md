# 分类调研原始报告 — notification / prue_backend / sdk/rust / 非 Rust / CI 结构

> WP-0 静态代码分析产物（探索代理逐文件精读，2026-12-01）。
> 合并视图见 `docs/testing/WP-0-TEST-CLASSIFICATION.md`。

## notification-service（tests/ 12 个 .rs = 11 测试 + common 夹具，共 66 个测试函数）

| 测试文件 | 用例数 | 主层级 | 依据 | 标签 |
|---|---|---|---|---|
| recipient_resolver_test.rs | 1 | L1 | expand_local 纯去重/展开逻辑 | in-memory |
| rate_limit_config_test.rs | 3 | L1 | rest::default_limits() 配置表断言 | 纯构造 |
| iam_client_test.rs | 3 | L2 | wiremock 桩 IAM HTTP；本地签 JWT + prime_cache，不碰 DB | wiremock, http-mock |
| integration_test.rs | 1（#[ignore]） | L3/L4 | 需真实 DATABASE_URL 的创建→投递→已读全流程 | mysql 外部库，默认跳过 |
| announcement_publish_test.rs | 7 | L3 | publish 全链（deliveries/outbox/幂等/投影） | mysql-shared/tc, runs-migrations |
| announcement_recipient_test.rs | 5 | L3 | role/dept scope 经本地投影解析投递 | mysql-shared/tc, runs-migrations |
| membership_projection_test.rs | 8 | L3 | apply_*/resolve/replace_projection（bootstrap、乱序丢弃） | mysql-shared/tc, runs-migrations |
| announcement_tenant_security_test.rs | 9 | L3 | 租户隔离 × 已读三态 × 过期 × 分页 total 全矩阵 | mysql-shared/tc, runs-migrations |
| welcome_consumer_test.rs | 3 | L3 | 直接调 ensure_welcome_for_user（无 RabbitMQ）；断言模板渲染、同事务 outbox 入队、幂等吸收重投；断言 SQL 用 JSON_EXTRACT（MySQL 方言） | mysql-shared/tc, runs-migrations |
| pg_roundtrip_test.rs | 9 | L3 | #![cfg(feature="postgres")]，TEST_PG_URL，每用例 CREATE DATABASE | postgres, runs-migrations, env-gated |
| rest_handler_test.rs | 17 | L4 | 真实 rest::router + tower oneshot（不监听 TCP）+ 真实 RS256 验签；内嵌手写 RESP2 假 Redis 服务器（TcpListener 127.0.0.1:0，故障注入+命令日志）；库经 spawn_db_env() 双方言选择（CI MySQL job 共享 MySQL / PG job TEST_PG_URL——两个 job 跑同一批用例） | http-server(axum oneshot), in-memory-fake(FakeRedis TCP), mysql+postgres 双方言, runs-migrations |

src/ 内嵌：38 个全 L1——main.rs 10（redact_url 凭据脱敏）、config.rs 14、db.rs 8（MIGRATIONS SQL 文本静态检查）、consumer/placeholder.rs 3、service/announcement_service.rs 2、routes/migration_state.rs 1。

tests/common/mod.rs 三条路径：①TEST_MYSQL_HOST/PORT 共享 MySQL；②testcontainers；③TEST_PG_URL + --features postgres。所有建库跑 db.ensure_schema()（runs-migrations）。

## prue_backend（tests/ 3 文件，15 用例）

| 测试文件 | 用例数 | 主层级 | 依据 | 标签 |
|---|---|---|---|---|
| menu_config_model_test.rs | 5 | L1 | ApiResponse/DTO/validate_routes_json | 纯构造 |
| menu_config_service_test.rs | 6 | L2（内存 SQLite） | MenuConfigService 业务：EtagConflict、乐观锁、软删版本号、_menu 剥离 | sqlite::memory:, in-memory-fake, runs-migrations(ensure_schema) |
| pg_roundtrip_test.rs | 4 | L3 | cfg(feature="postgres") + TEST_PG_URL；同一份 SQL 的 PG 臂 | postgres, runs-migrations, env-gated |

SQLite 双方言路径确认：Cargo.toml default = ["mysql","sqlite"]（postgres 显式开启）。`menu_config_service_test` 走 `init_pool("sqlite::memory:")` 测同一份服务层 SQL 的 SQLite 臂（L2 偏 L3：真实 SQL 全内存）；MySQL 臂无本地集成测试文件，由 CI 覆盖。JWKS 端点 http://localhost:0 不碰网络。

src/ 内嵌：8 个全 L1（sanitize.rs 4、etag.rs 3、migration_state.rs 1）。

## sdk/rust 六 crate（11 文件，92 用例）

| crate / 文件 | 用例数 | 主层级 | 特别识别 |
|---|---|---|---|
| digua-http-client/tests/classify_status_test.rs | 5 | L1 | 状态码→SdkError 映射表 300–599 全扫描 |
| digua-http-client/tests/cache_test.rs | 3 | L2 | ServiceTokenCache 闭包计数 |
| digua-http-client/tests/client_test.rs | 2 | L2 | 自写 MockTransport |
| digua-http-client/tests/sdk_base_test.rs | 3 | L2 | CountingTransport + builder 配置 |
| digua-http-client/tests/integration_test.rs | 1 | L4 | wiremock 端到端 |
| digua-http-client/tests/transport_test.rs | 13 | L4/L2 | 真实 TCP 监听（127.0.0.1:0）手写 FakeServer（HTTP/1.1、连接级故障注入、连接计数）+ wiremock |
| iam-service-sdk/tests/client_test.rs | 19 | L2/L4 | wiremock 契约（login/refresh/users/roles/permissions；404→NotFound、409→Conflict） |
| file-service-sdk/tests/client_test.rs | 17 | L2/L4 | wiremock；multipart 体断言；三路径 × 11 状态码矩阵；Network 用例 bind 后立即 drop listener 制造确定关闭端口 |
| token-service-sdk/tests/client_test.rs | 14 | L2/L4 | wiremock；R1-03 URL 编码（hostile path/query 经 received_requests 断言） |
| notification-service-sdk/tests/client_test.rs | 7 | L2/L4 | wiremock |
| audit-service-sdk/tests/client_test.rs | 8 | L2/L4 | wiremock |

src/ 内嵌：仅 iam-service-sdk/src/model.rs 3（L1）。无 doc-test 代码块。

## 非 Rust 测试盘点

### JS/TS（23 个测试源文件；inventory 实测 227 个可执行用例，另有 7 个因 fixture 缺失不可执行）
- packages/cli/test/*.test.js（9，node:test，87 用例：assets 6/cli 5/context 3/contract 8/docker-build 15/release 28/spawn 3/spec 12/tool-codes 7；纯解析/计划/tmpdir）
- packages/http/src/client.test.ts（1，vitest，15）
- scripts/check-db-naming.test.js（27）/ check-pg-migrations.test.js（7）/ update-image-env.test.js（12）——node:test，共 46
- sdk TS SDK（10 文件，vitest，87：iam 55 + audit 9 + file 10 + notification 6 + prue 7）——全部 fakeFetch 注入，无真实网络
- packages/contracts 无测试（仅 typecheck）

### Java（JUnit 5，11 测试类，35 个声明用例；本轮 sdk/java 执行 30，examples/java8-webapi 的 5 个未执行）
- sdk/java 8 模块：common 4、digua-http-client 6、notification-sdk 11、token-client-sdk 5、token-user-sdk 1、user-client-sdk 1、user-user-sdk 2
- examples/java8-webapi：3 类/5 @Test
- 运行：mvn -B test -f sdk/java/pom.xml

### E2E（tests/e2e）
- vitest + supertest + YAML 数据驱动（api/vitest.config.ts：globalSetup、20s 超时、retry 可配）
- api/runner/run.e2e.test.ts 1 个 vitest it 循环执行 14 个 YAML suite；api/cases/*.yaml 顶层条目 261（实际用例约 245±），覆盖 auth/iam/notification/file/audit/token/menu/gateway/跨租户
- 运行：pnpm -C tests/e2e run test:api；smoke：E2E_SMOKE=1
- 前置：infrastructure compose 全栈（api-gateway :3000 + MySQL）；globalSetup 健康预检 → DB 重置/种子 → 注册登录 admin → .token.json；产出 xlsx 报告

### Load（tests/load）
9 个 k6 脚本（baseline/mixed/login-throttle/s2-login/s3-iam-crud/s4-notify-announce/s5-config-crud/s6-file-upload/s7-outbox-endtoend），目标 BASE_URL 默认 localhost:3000，不在任何 CI。

### Cargo bench / doc tests
无 #[bench]、无 benches/、无 criterion。scripts/bench.js 是 Node 写的 GET /health 压测器。doc tests 全仓 0 代码块。

## CI 测试执行结构

### GitHub Actions
| workflow | job | 跑什么 | 层/依赖 |
|---|---|---|---|
| core-crates.yml | test-common-error | cargo test -p digua_common_error --lib | L1 |
| dialect-matrix.yml | test-sqlite | -p digua_common_db --features sqlite | L3 嵌入式 |
| | test-mysql | --features mysql | L3 service container mysql:8.0 |
| | test-postgres | --features postgres + TEST_PG_URL | L3 postgres:16 |
| | test-services | audit/file/notification --features mysql | L3/L4 mysql:8.0 共享容器 |
| | test-services-postgres ×3 matrix | iam / token / rest(file+audit+prue+notification) --features postgres | L3/L4 postgres:16+mysql:8.0；fail-fast:false 三路并行（~3m20s） |
| logic-tests.yml | test-logic | node scripts/test-logic.js = cargo test --workspace --lib + PURE/MEMORY/SQLITE 白名单集成文件；断言 TEST_MYSQL_HOST/TEST_PG_URL/REDIS_URL/DATABASE_URL 未设 | 无容器 |
| test-inventory.yml | inventory | node scripts/test-inventory.js（不执行测试） | — |
| openapi-generation-validation.yml | generate-and-check | dump-openapi-specs + git diff | — |
| java8-example-integration.yml | java8-sdk-and-example | mvn -Pjava8 clean install/verify（JUnit5） | JDK8 |
| java-sdk-maven-central.yml | verify | Java 8/17/21 mvn verify | tag+发布前置 |
| public-release.yml | validate-release-candidate | fmt/clippy → cargo test --workspace --lib → 6 Rust SDK 集成测试 → gates → test:cli → npm 构建 | 无 DB；SDK 层全跑 |

### GitLab CI
stages：cleanup → test → build → e2e → perf。
- test：cargo test --workspace --lib（先 --no-run）；check-service-standard/spec/contracts/update-image-env（+node --test update-image-env.test.js）/doc-links/todo-docs；@digua/http vitest + contracts typecheck；java-sdk-drift；java_sdk_test mvn -B verify
- e2e：e2e_api_test（tests/e2e 打 STAGING_BASE_URL；main 阻断）；e2e_migration_state_test（SSH 反向隧道 staging 六服务端口 → node scripts/e2e-migration-state.js）
- perf stage 已声明但无 job

## 汇总

| 块 | 文件数 | 用例数估计 |
|---|---|---|
| notification tests/ | 12 .rs | 66（src +38 全 L1） |
| prue_backend tests/ | 3 | 15（src +8 全 L1） |
| sdk/rust | 11 | 92（src +3） |
| JS/TS | 23 | ~235 |
| Java | 11 类 | 35 |
| E2E | 1 runner + 14 YAML | ~245 |
| load（k6） | 9 脚本 | —（无 CI） |

层级分布直觉：L1 大头在 --workspace --lib（logic-tests/public-release/GitLab 都跑）；L3 由 dialect-matrix 三臂 + 服务 pg_roundtrip/共享 MySQL 承担；L4 集中在 rest_handler_test 与 5 个 SDK wiremock；L5 仅 tests/e2e（GitLab 打 staging）+ tests/load（无 CI）。
