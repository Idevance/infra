# 分类调研原始报告 — libs/（18 crates）

> WP-0 静态代码分析产物（探索代理逐文件精读，2026-12-01）。
> 合并视图见 `docs/testing/WP-0-TEST-CLASSIFICATION.md`。

## authz
- tests/perm_probe.rs：L1（权限码常量可导出、is_valid 通过）
- tests/verify_aud_test.rs：L4（aud 校验中间件 + JWT 签发/验签，in-process oneshot 无网络/DB）— axum-oneshot, jwt
- src 内嵌：0

## common
- tests/password_test.rs：L1（hash/verify 纯加密往返）
- src 内嵌：0

## common-cache
- tests/blacklist_service_test.rs：L2（黑名单业务契约，MemoryCache+FailingCache+注入时钟）— in-memory-fake
- tests/cache_test.rs：L1（MemoryCache 数据结构语义，被测对象本身）— in-memory
- tests/shared_redis_cache_test.rs：L4（真 Redis TTL/往返，REDIS_URL 未设则 skip）— redis env-gated
- tests/tiered_cache_test.rs：L2（TieredCache 写穿/回填，MockRemoteCache）— in-memory-fake
- src 内嵌：blacklist.rs 1（L2）

## common-config
- tests/config_test.rs：L1（env/TOML 加载与默认值）— env-var
- tests/hot_config_test.rs：L1（HotConfig 热更新回调 + Secret 掩码）
- tests/provider_test.rs：L4（HTTP 拉取配置中心 200/404/坏 JSON）— wiremock
- src 内嵌：0

## common-consul
- tests/registration.rs：L4（注册/注销/guard 生命周期对 mock Consul 的 HTTP 契约；前 4 用例 env 契约解析属 L1 成分）— wiremock, env-var（ENV_LOCK 串行，5s deadline）

## common-crypto
- tests/crypto_test.rs：L1（password/AEAD 纯加密往返与错误路径）
- src 内嵌：hash.rs 3、hmac.rs 2、kms.rs 2（LocalKms 内存主密钥）、rsa.rs 3，共 10，全 L1

## common-db
- tests/dbpool_test.rs：L3（init_pool 连接/方言/时区锁定/marker 探测/ping——DB 连接层本身）— pg-shared skip-gated
- tests/dialect_test.rs：L1（URL→方言解析、now_expr/分页/标识符转义纯字符串断言）
- tests/pg_migration_test.rs：L3（迁移 SQL 独立 schema 逐条执行 + information_schema 断言；末用例迁移文本静态检查属 L1）— pg-shared, runs-migrations
- tests/pg_test.rs：L3（pool 行为、probe_marker、会话时区、占位符风格）— pg-shared
- tests/query_macro_test.rs：L3（db_*! 宏产出的 SQL 真实执行）— sqlite in-memory + pg-shared
- tests/scope_test.rs：L1（WithTenantScope 生成 SQL 字符串断言，不执行）
- tests/sql_render_test.rs：L1（render 状态机/占位符契约）
- tests/sqlite_fixture_test.rs：L3（SqliteFixture 工具自身：临时文件+跑迁移+隔离性）— sqlite tempfile, disk-io, test-kit feature
- src 内嵌：dialect/mod.rs 1、sql.rs 7、migration_state.rs 5，共 13，全 L1
- 特别识别：①轻——query_macro_test 构造期即可判定的错误仍建 sqlite+seed；③轻——SqliteFixture 每实例 tempfile 且重复 read 全部迁移 SQL（无缓存）；④⑤——sqlite_fixture 两用例各自全量跑迁移；pg/query_macro 每测各自 init_pool（无 OnceCell 共享）

## common-error
- tests/error_test.rs：L1（AppError kind/code 映射，不碰 DB）
- src 内嵌：lib.rs 7（IntoResponse 脱敏/Display），L1

## common-event
- tests/consumer_redelivery.rs：L4（消费者三态 DLQ/requeue/升级对真 RabbitMQ）— rabbitmq-testcontainers, OnceCell 共享容器（正面模式）
- tests/enqueue_trace_id_test.rs：L1（fill_trace_id 纯函数）
- tests/enqueue_writes_trace_id_to_db.rs：L3（trace_id 写 MySQL envelope_json）— mysql-testcontainers, per-test-container
- tests/ephemeral_subscribe.rs：L4（ephemeral 队列 fanout-to-all）— rabbitmq-testcontainers, per-test-container
- tests/error_classes.rs：L1
- tests/event_trait.rs：L1（Envelope 填充/序列化/UUIDv7）
- tests/events_codegen.rs：L1（事件常量与 routing key 契约）
- tests/outbox_pg_test.rs：L3（SqlOutboxRepo PG 幂等/LIMIT/IN 编号）— pg-shared, per-test DROP/CREATE
- tests/outbox_repo.rs：L3（MySqlOutboxRepo enqueue→claim→mark 往返）— mysql-testcontainers ×2
- tests/outbox_sql_test.rs：L1（outbox SQL 纯构造断言）
- tests/perm_epoch.rs：L3（perm_epoch 单调写依赖真 Redis）— redis-testcontainers, per-test-container
- tests/rabbit_integration.rs：L4（outbox + publisher + consumer 全链路）— rabbitmq+mysql-testcontainers ×2
- src 内嵌：0
- 特别识别：④⑤——outbox_repo/rabbit_integration/ephemeral_subscribe/perm_epoch 每测全新容器（对比 consumer_redelivery OnceCell 共享）；outbox_pg 4 用例各自 init_pool + DROP/CREATE 同构表

## common-health
- tests/health_test.rs：L4（health_routes live/ready/shutdown 经 HTTP，oneshot in-process）

## common-http
- tests/http_test.rs：L1（HttpClient builder 配置）
- tests/resilient_test.rs：L4（重试/断路器/超时对本地真实 axum TCP 服务器）
- tests/resilient_streaming_test.rs：L4（流式分块、5xx 不重试）
- src 内嵌：circuit_breaker 7、config 3、observer 2、retry 6（全 L1）、resilient.rs 4（L4 起真实本地 TCP），共 22

## common-jwt
- tests/cache_test.rs：L1（parse_jwks 纯解析）
- tests/service_jwt_test.rs：L4（ServiceJwtCache HTTP 铸造：wiremock 断言 aud/tid、不可达 URL、缓存键隔离）— wiremock
- tests/verify_test.rs：L1（sign/verify 往返与四类错误分类，CPU-only）
- src 内嵌：cache.rs 3（L1）

## common-log
- tests/audit_test.rs：L2（AuditClient 无端点缓冲路径）— in-memory-fake；**3 用例零断言**（只求 Ok，名不副实）
- tests/log_test.rs：L1（RequestId 生成/透传）

## common-ratelimit
- tests/unit_test.rs：L1（Limit 字段/常量，声明 Redis 逻辑不在此测）
- src 内嵌：lib.rs 1——**同义反复测试**（multiple_requests_from_same_identity_are_counted 仅断言 format! 产物互异，未触达限流/Redis 逻辑）

## common-telemetry
- tests/current_trace_id_test.rs：L1（tracing scope 下纯函数行为）

## common-telemetry-axum
- tests/access_log_trace_id.rs：L4（trace 中间件 + JSON 日志捕获 + X-Trace-Id 一致性，oneshot）

## common-validator
- tests/validator_test.rs：L1（手机号/密码强度纯校验）

## jwt-ctx
- tests/extractor_test.rs：L4（Principal extractor + 验签 + 401 空 body 防泄露，oneshot）
- tests/from_token_test.rs：L1（内存 JWKS 验签，无 Router）
- tests/principal_tenant_test.rs：L1（手工 base64 伪造 payload 的 tid 解析）
- tests/principal_test.rs：L1（HeaderMap 构造解析、角色/权限过滤、ct 标志）
- tests/scope_test.rs：L1/L2（TenantScope 提取直接调 from_request_parts，真 RSA 签名 token 内存验证）
- src 内嵌：0

## libs/ 汇总

**tests/ 文件层分布（51 个文件）**

| 层 | 文件数 | 文件 |
|---|---|---|
| L1 | 27 | password, cache_test(cache), config/hot_config, crypto, dialect, scope(db), sql_render, error, enqueue_trace_id, error_classes, event_trait, events_codegen, outbox_sql, http_test, cache_test(jwt), verify_test, audit_test(弱), log_test, unit_test, current_trace_id, validator, perm_probe, from_token, principal_tenant, principal, scope(jwt-ctx) |
| L2 | 2 | blacklist_service_test, tiered_cache_test |
| L3 | 9 | dbpool, pg_migration, pg_test, query_macro, sqlite_fixture, enqueue_writes_trace_id, outbox_pg, outbox_repo, perm_epoch |
| L4 | 13 | verify_aud, provider, registration, shared_redis, consumer_redelivery, ephemeral_subscribe, rabbit_integration, health, resilient, resilient_streaming, service_jwt, access_log_trace_id, extractor |
| L5 | 0 | — |

**用例数估计**：tests/ 约 277（pg-shared/redis/testcontainers 类约 40 个受 env/feature 门控，缺基础设施时 `[skip]` 通过）；src/ 内嵌 57（L1 54、L2 1、L4 2）；合计约 334。

**共同模式**：
1. env-gated skip 约定（TEST_PG_URL/REDIS_URL 未设 → `[skip]` 通过）
2. feature 门控（postgres/sqlite/redis/test-kit）
3. testcontainers：MySQL（--innodb-use-native-aio=0）、RabbitMQ、Redis；两种生命周期并存——OnceCell 共享（consumer_redelivery，正面）vs 每测全新容器（outbox_repo/rabbit_integration/ephemeral_subscribe/perm_epoch，成本高）
4. SqliteFixture（test-kit）：tempfile + 按文件名排序 raw_sql 执行迁移（非 sqlx migrate 版本表）
5. wiremock 统一用于外部 HTTP（config provider、Consul、token-service），expect(n) 验证调用次数
6. axum oneshot in-process 起完整 Router（无端口监听）
7. JWT fixtures 复用（common-jwt/tests/fixtures/*.pem 被 authz、jwt-ctx、common-jwt include_str 共享）；签名篡改用确定性翻转手法
8. libs 内无 mysql-shared（TEST_MYSQL_HOST）模式——MySQL 一律 testcontainers；共享 PG（coder-test-pg:5434）是 libs 唯一共享 DB
9. 注入时钟（NowMsFn）使过期逻辑零 sleep、确定（blacklist）
10. pg_migration_test 用与服务 ensure_schema 相同的 split(';')+剥注释逻辑验证迁移可执行性

**改进点（按严重度）**：
1. 劣化/零断言用例：common-ratelimit lib.rs（同义反复）、common-log audit_test（3 用例无断言）
2. 容器级重复初始化：common-event 4 个文件每测起新容器，可套用 OnceCell 共享模式
3. 每测重复 init_pool/DROP-CREATE（pg_test、outbox_pg_test、query_macro sqlite 9 连 seed）——可用共享 pool + 事务回滚或表名隔离收敛
4. SqliteFixture 每实例重复读迁移目录文本可缓存
