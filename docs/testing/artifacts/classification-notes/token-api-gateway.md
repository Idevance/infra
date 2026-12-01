# 分类调研原始报告 — token-service / api-gateway

> WP-0 静态代码分析产物（探索代理逐文件精读，2026-12-01）。
> 合并视图见 `docs/testing/WP-0-TEST-CLASSIFICATION.md`。

## 通用基建（token-service/tests/common/mod.rs）

`spawn_mysql()` 在 `TEST_MYSQL_HOST/PORT` 存在时连共享 MySQL `CREATE DATABASE test_<pkg>_<pid>_<uuid>`，否则 testcontainers 起 MySQL 容器（`std::mem::forget` 防回收）；随后**每个测试各建一个全新库并按序跑全部 V001–V008 迁移**；`build_state()` 用 fixture PEM（include_str，不落盘）内存构造完整 `TokenServerState`。api-gateway **无 wiremock**——实测为本地 axum server（TcpListener 127.0.0.1:0）+ oneshot + 内存 fake。

## token-service

### tests/ 文件（30 个测试文件 + common）

| 文件 | 主层级 | 依据 | 标签 | 用例数 |
|---|---|---|---|---|
| swagger_test.rs | L1 | 纯 OpenAPI 文档序列化断言，无任何基础设施 | (纯) | 2 |
| issuer_test.rs | L1 | TokenIssuer 签发/验签纯逻辑，无 DB/网络 | crypto-heavy（每测试 `RS256KeyPair::generate(2048)`） | 10 |
| oauth_client_test.rs | L3 | oauth_client_svc 的 CRUD/分页/审计语义在真库验证 | mysql-shared, runs-migrations | 13 |
| revoke_test.rs | L3 | revoke_svc 即 INSERT+SELECT 存储语义（含 TTL 过期 sleep 2s） | mysql-shared, runs-migrations | 4 |
| refresh_marker_test.rs | L3 | refresh_svc 存储标记语义 | mysql-shared, runs-migrations | 3 |
| auth_code_test.rs | L3 | auth_code_svc 存储语义 + DB 级并发一次性消费 | mysql-shared, runs-migrations | 5 |
| migration_marker_test.rs | L3 | ensure_schema 哨兵/ALTER 迁移语义 | mysql-shared, runs-migrations | 1 |
| mysql_grant_unique_test.rs | L3 | V005 迁移中断恢复/PK 契约（MySQL 半边，`#![cfg(feature="mysql")]`） | mysql-shared, runs-migrations, feature-gated | 6 |
| pg_grant_unique_test.rs | L3 | V005 迁移矩阵 PG 半边，逐测试 CREATE DATABASE + ensure_schema | postgres(TEST_PG_URL), runs-migrations, feature-gated, skip-if-no-env | 12 |
| pg_roundtrip_test.rs | L3 | 同一份 SQL 在 PG 的类型/幂等往返（TIMESTAMPTZ/JSONB/23505） | postgres, runs-migrations, skip-if-no-env | 9 |
| bootstrap_v008_concurrency_test.rs | L3 | V008 迁移⊗rotate 行锁并发与终态不变式（MySQL） | mysql-shared, runs-migrations, performance_schema 锁观测 | 8 |
| bootstrap_v008_concurrency_pg_test.rs | L3 | 上者 PG 复验 | postgres, runs-migrations, skip-if-no-env | 9 |
| bootstrap_seed_config_test.rs | L3 | SeedConfig 文件加载 + 摘要落库 + V008 明文转换/兜底读 | mysql-shared, runs-migrations, disk-io（temp_dir 写 seed JSON） | 8 |
| integration_test.rs | L4 | 5 个 svc 模块链（auth_code→refresh→revoke→client）不经 HTTP | mysql-shared, runs-migrations | 1 |
| api_key_test.rs | L4 | HTTP(oneshot) + 真库的 api-key/oauth-client 创建与绑定 | mysql-shared, runs-migrations, app-spawn(oneshot) | 3 |
| api_key_auth_test.rs | L4 | 路由鉴权中间件 + service-jwt 签发/验签 + 真库 | mysql-shared, runs-migrations, app-spawn | 5 |
| client_credentials_test.rs | L4 | grant 流 HTTP + client 查库 + JWT 验签 | mysql-shared, runs-migrations, app-spawn | 7 |
| resource_token_auth_test.rs | L4 | /tokens/resource 认证回归（oneshot + 真库） | mysql-shared, runs-migrations, app-spawn | 3 |
| service_jwt_test.rs | L4 | /tokens/service-jwt 签发 + bootstrap token 表 + grant 表 | mysql-shared, runs-migrations, app-spawn | 9 |
| service_jwt_grant_test.rs | L4 | grant 签发面/轮换/负向授权矩阵（oneshot+真库） | mysql-shared, runs-migrations, app-spawn | 21 |
| service_jwt_grant_admin_test.rs | L4 | grant 管理 API 双入口鉴权/CRUD/审计/签发联动 | mysql-shared, runs-migrations, app-spawn | 30 |
| bootstrap_token_admin_test.rs | L4 | Bootstrap Token 管理面两层鉴权 + AUTH-FIX1 验收矩阵 | mysql-shared, runs-migrations, app-spawn | 23 |
| bootstrap_token_admin_pg_test.rs | L4 | 上者 PG 核心矩阵复验 | postgres, runs-migrations, app-spawn, skip-if-no-env | 5 |
| bootstrap_token_web_test.rs | L4 | user-jwt + 权限码的 web 管理端点 | mysql-shared, runs-migrations, app-spawn | 14 |
| bootstrap_fresh_deploy_test.rs | L4 | 启动 seed→readiness→ensure-grants 全链（直调 handler） | mysql-shared, runs-migrations | 5 |
| bootstrap_digest_auth_test.rs | L4 | 凭证摘要全链路（create/rotate/grace/禁用 + HTTP 兑换） | mysql-shared, runs-migrations, app-spawn, disk-io（1 例 temp JSON） | 4 |
| consumer_grant_matrix_test.rs | L4 | 外部消费者 grant×audience 授权矩阵 + 审计 | mysql-shared, runs-migrations, app-spawn | 2 |
| ensure_grants_atomicity_test.rs | L4 | ensure-grants 事务原子性（触发器故障注入，双方言） | mysql-shared, runs-migrations, postgres(可选), app-spawn, trigger-DDL | 12 |
| service_jwt_grant_atomicity_test.rs | L4 | grant/审计原子性（审计表改名注入 + JoinSet 并发，双方言） | mysql-shared, runs-migrations, postgres(可选), app-spawn | 16 |
| refresh_tenant_binding_test.rs | L4 | 刷新租户绑定：HTTP + 真库 + 本地 mock IAM axum server | mysql-shared, runs-migrations, bind-localhost, app-spawn | 5 |

### src/ 内嵌单测（共 129 例）

| 模块 | 数量 | 层级 | 说明 |
|---|---|---|---|
| routes/keystore.rs | 41 | L1(+disk) | 密钥生命周期/轮换状态机；每测试 RSA-2048 生成 + tempfile 落盘 keystore.json |
| models/bootstrap_token.rs | 28 | L1 | parse_seed_file 校验、摘要格式、dev_default（纯） |
| config.rs | 24 | L1 | YAML 解析/校验/env overlay（纯） |
| routes/refresh.rs | 10 | L1 | tid 解码/租户绑定；每测试 RSA keypair 生成（crypto-heavy） |
| db.rs | 7 | L1 | MIGRATIONS 静态契约：marker 表、版本序、PG 方言类型（纯字符串检查，不连库） |
| models/service_jwt_grant.rs | 6 | L1 | canonical owner/身份校验/Actor 序列化 |
| routes/jwks.rs | 3 | L1 | JWKS 构造；RSA keypair 生成 + 1 例 tempdir |
| routes/service_jwt_grant_admin.rs | 3 | L1 | request-id header 解析 |
| secret.rs | 2 | L1 | argon2 哈希/升级（CPU 中等） |
| audit.rs | 2 | L1(+disk) | 审计台账 append-only；tempfile |
| routes/keys_admin.rs / migration_state.rs | 1+2 | L1 | 纯映射/描述符 |

### 特别识别（token-service）

1. ①业务逻辑跑在 DB 上：`revoke_test.rs`（幂等/过期等纯语义规则，4 测试各起一个全新 MySQL 库+全量迁移）、`refresh_marker_test.rs`、`auth_code_test.rs` 同款——断言本质是 L1/L2 级，却付 L3/L4 成本。无 SQLite。
2. ②SQL CRUD 却起完整应用：`api_key_test.rs`（3 个 HTTP 用例核心是 CRUD+字段序列化）；`bootstrap_token_web_test.rs` 的 CRUD 部分搭在完整权限中间件栈上（权限矩阵本身是被测对象，属合理）。对照组 `pg_roundtrip_test.rs` 是正确姿势（纯 SQL 不起 app）。
3. ③非必要磁盘 I/O：`bootstrap_digest_auth_test.rs` 末例为喂 `SeedConfig::from_file` 写 temp JSON（本可用 seed_pairs）；`bootstrap_seed_config_test.rs` 3-4 例同理（0600 权限断言属必要）；src/keystore.rs 41 例每例写 keystore.json（持久化是被测语义，属必要但放大成本）。
4. ④每测试重复跑 migration：全部 MySQL 测试文件——每用例 `spawn_mysql()` 新建库并跑完整 V001–V008（rust_step + SQL 逐条）。PG 文件每用例 CREATE DATABASE + `ensure_schema`。共享 MySQL 模式省掉容器启动但没省迁移。
5. ⑤重复初始化相同 DB：`service_jwt_grant_admin_test.rs`（30×）、`bootstrap_token_admin_test.rs`（23×）、`service_jwt_grant_test.rs`（21×）、`bootstrap_token_web_test.rs`（14×）、`oauth_client_test.rs`（13×）、`ensure_grants_atomicity_test.rs`（12×MySQL + PG 半边 12×）、`pg_grant_unique_test.rs`（12×）。无任何池/库复用机制。
6. ⑥L1/L2 逻辑放 L3/L4 环境：同①（revoke/refresh_marker/auth_code）；次级：`oauth_client_test.rs` 末尾 2 个纯函数测试住在 L3 文件里。
7. ⑦RSA/CPU 重操作：`tests/issuer_test.rs`（10×RSA-2048）；api-gateway `tests/jwt_test.rs`（约 8×RSA-2048）；src/keystore.rs（41×RSA-2048 + 落盘，内嵌套件最重）；src/routes/refresh.rs（10×keypair）、src/routes/jwks.rs（3×）。其余 HTTP 测试复用 fixture PEM（include_str）。

## api-gateway

### tests/ 文件（11 个）

| 文件 | 主层级 | 依据 | 标签 | 用例数 |
|---|---|---|---|---|
| blacklist_key_test.rs | L1 | blacklist_key 纯 key 拼接契约 | (纯) | 4 |
| middleware_test.rs | L1 | is_public_route 纯路由匹配逻辑 | (纯) | 8 |
| template_test.rs | L1 | 模板 parse/extract/render 纯逻辑 | (纯) | 8 |
| rate_limit_test.rs | L1 | 限流配置匹配数学；2 例 `#[ignore="needs real Redis"]` 占位 | in-memory | 5 |
| routes_loader_test.rs | L1(+disk) | load_routes 单测，tempdir 真实 TOML 小文件 | disk-io | 6 |
| jwt_test.rs | L1 | JWT 签发/验签语义（不起服务） | crypto-heavy（每测试 RSA-2048 生成，共约 8 次） | 7 |
| integration_test.rs | L2 | 测试文件内自建 fake app（mod api_gateway 的桩 Router），oneshot；不触碰真实网关代码 | in-memory-fake, app-spawn(fake), oneshot | 6 |
| tracing_mw_test.rs | L4 | 真实遥测中间件 + oneshot 断言 trace 头 | app-spawn(oneshot) | 3 |
| resilience_test.rs | L4 | ResilientClient 对本地 axum server：重试透传/超时→504/连接→502 | bind-localhost, http-server, sleep 400ms | 3 |
| router_streaming_test.rs | L4 | 真实 `router::forward_to_service` + 本地 axum server（SSE 流式/缓冲） | bind-localhost, http-server | 2 |
| blacklist_test.rs | L4 | 直连真实 Redis 的黑名单读写/TTL/隔离（无 REDIS_URL 则 skip） | redis(REDIS_URL env-gated), sleep 2s | 5 |

### src/ 内嵌单测（共 35 例）

config.rs 10（L1）、template.rs 7（L1）、middleware/mod.rs 5（L1）、perm_epoch_cache.rs 4（L1/L2，1 例 sleep 2ms）、perm_epoch.rs 3（L1）、main.rs 3（L1）、router.rs 1（L2）、lib.rs 1（L1）、resilience_metrics.rs 1（L1）。

### 特别识别（api-gateway）

1. 无 DB 类测试（Redis 直连属外部集成，正当）。`integration_test.rs` 反向问题——起了"应用"但全是测试内桩，真实网关装配零覆盖（假阴性风险）。
2. `routes_loader_test.rs` 用 tempdir 真盘（loader 语义需要文件系统，属必要但可用内存 mock 抽象规避）。
3. `integration_test.rs` 是唯一 ⑥ 实例（本应 L4 测真实 `create_app`，实为自造 fake，归 L2）。
4. `jwt_test.rs` 每测试生成 RSA-2048（7 测试/约 8 次）——本可用共享 fixture PEM（token-service 已是此做法）。

## 汇总

| 维度 | token-service | api-gateway |
|---|---|---|
| tests/ 文件数 | 30（+common/mod.rs） | 11 |
| L1 文件 | 2 | 6 |
| L2 文件 | 0 | 1（integration_test，fake app） |
| L3 文件 | 11 | 0 |
| L4 文件 | 17 | 4 |
| L5 文件 | 0 | 0 |
| tests/ 用例数 | 约 255（PG 侧 26+26 例受 feature=postgres+TEST_PG_URL 双重门控，缺省 skip；mysql_grant_unique 受 feature=mysql 门控） | 57（blacklist 5 例无 REDIS_URL 时 skip；rate_limit 2 例 #[ignore]） |
| src 内嵌用例数 | 129 | 35 |

**瓶颈候选**：①无 TEST_MYSQL_HOST 时 testcontainers 回退（每 target 一个 MySQL 容器）；②service_jwt_grant_admin_test.rs（30 用例 × 新库+全量迁移 × 8 Router 装配）；③bootstrap_token_admin_test.rs（23×）与 service_jwt_grant_test.rs（21×）同型；④atomicity/v008_concurrency（迁移 + DDL 注入 + 行锁等待，PG 半边再翻倍）；⑤固定 sleep（revoke/auth_code/blacklist 各 2s TTL；resilience 400ms）；⑥CPU 重（issuer 10×RSA、jwt_test 8×RSA、keystore.rs 41×RSA+落盘）。

**结构性建议信号**：token-service 每用例全量迁移是最大重复成本（约 190+ 次 MySQL 迁移链执行/全量跑一轮）；可引入 per-target 共享模板库（CREATE DATABASE ... TEMPLATE）或快照克隆消除；revoke/refresh_marker/auth_code 可下沉为内存 fake 的 L2。
