# WP-1C-03 Stage A — OAuthClientStore 实施计划

**状态：READY FOR INDEPENDENT REVIEW**  
**本阶段未实施代码。** 本文是后续实施任务拆分和验收清单。

## 1. 实施目标

在 token-service 内完成独立 OAuthClientStore + SQL 实现 + InMemory 实现 + 双实现 Contract 测试。业务行为测试转入 L2，MySQL 与 PostgreSQL 的 SQL/类型/LIKE 语义仍由真实数据库验证。

严格限制为一个服务、一个 Store 域。不得顺手改 TokenStore、IAM、Notification、Service JWT Grant、schema 或 CI。

## 2. 文件级改动清单

### 生产源码

| 文件 | 预期变更 |
|---|---|
| services/token-service/src/store/mod.rs | 注册 oauth_client、mysql_oauth_client 模块；保留现有 TokenStore API 不变 |
| services/token-service/src/store/oauth_client.rs | 新增 trait、query/page 类型和 error 类型 |
| services/token-service/src/store/mysql_oauth_client.rs | 新增 SQL 实现；从 oauth_client_svc.rs 搬迁原 SQL，逐句核对 |
| services/token-service/src/store/in_memory_oauth_client.rs | 新增 InMemory 实现；仅 test / test-kit 可用 |
| services/token-service/src/service/oauth_client_svc.rs | 保留现有 public service 函数签名；提取 store-aware 业务逻辑；默认 seed/patch/secret 仍在 service |

### 测试源码

| 文件 | 预期变更 |
|---|---|
| services/token-service/tests/oauth_client_store_inmemory_test.rs | 新增 L2 行为测试，不启动 DB/容器、不写盘 |
| services/token-service/tests/oauth_client_store_contract_test.rs | 共享 Contract：InMemory、MySQL SQL Store、PG SQL Store |
| services/token-service/tests/oauth_client_test.rs | 将原 11 个 DB 行为用例拆分/收敛为 L2 + SQL Contract；保留 2 个纯函数测试或迁入既有 unit target |
| services/token-service/tests/oauth_client_pg_test.rs（若共享 Contract 无法承载 feature gate） | 仅放 PG 专属真实数据库验证，不复制业务逻辑测试全集 |

### 配置

- 复用当前 test-kit feature 模式（已由 TokenStore 引入），不新增根 workspace feature。
- 若需要调整 integration-test required-features，只修改 token-service Cargo.toml 的必要条目。
- 不改 CI workflow；现有 test target 必须被现有逻辑/服务测试命令发现。

## 3. L2 新增/迁移测试矩阵

以下行为必须由 InMemory Store 承载，且不启动 MySQL、PostgreSQL、Redis、HTTP server 或 testcontainers：

| 场景 | 预期断言 |
|---|---|
| 默认客户端首次 seed | 空 Store 插入 4 条，返回 4 |
| 默认客户端重复 seed | count 非零返回 0，不覆盖现有数据 |
| find existing / missing | 返回完整 Client / None |
| insert | 字段、JSON vectors、可选 user_id/expiry 保留 |
| list 全量 | items、total 正确 |
| list keyword | client_id 与 name 均可命中 |
| list status | active/disabled 过滤正确 |
| list pagination | page 下界、size clamp、offset、total/items 一致 |
| update patch | 仅指定字段变更；未指定字段保持原值 |
| update missing | false，不创建新记录 |
| delete existing / missing | 首次 true，重复 false |
| reset secret | hash 更新；service 返回 40 字符明文；明文不落入 Store |
| reset missing | None |
| error propagation | forced error 映射为现有 service error，不吞错 |

部分场景可组合在一个测试中，但不能删掉原断言维度。原有 2 个纯逻辑测试仍保留：client secret 长度/字符集、client ID slug/fallback/随机后缀形态。

## 4. SQL Contract 与数据库测试保留清单

必须保留真实 SQL 验证：
1. MySQL：insert/find 往返，permissions/grant_types JSON decode。
2. PostgreSQL：insert/find 往返，JSONB 与 sqlx Json 类型兼容。
3. list：keyword/status 过滤、LIKE wildcard（%/_）、分页排序、COUNT 与 items 过滤一致。
4. update：可选字段写入、updated_at 显式更新行为。
5. delete：affected rows true/false。
6. reset secret：hash 持久化，未知 client 不写入。
7. seed：空表四条默认值、非空不重复 seed；不得通过 InMemory 结果代替 SQL 验证。
8. user_id / expires_at 可选字段的 DB 往返。
9. 方言差异用例：大小写 collation 与反斜杠 LIKE escape，使用各自方言预期，不要求 InMemory 伪造数据库 collation。

必须保留现有其他 Token SQL 测试：
- pg_roundtrip_test.rs
- mysql_grant_unique_test.rs / pg_grant_unique_test.rs
- service_jwt_grant_atomicity_test.rs
- bootstrap_v008_concurrency_test.rs / PG 对应测试
- migration marker / ensure_schema 测试
- TokenStore 对应 SQL Contract 和测试

## 5. Contract 测试组织

建议将共享行为放入一个 Contract helper，分别对 InMemory 与 SQL Store 执行：
- 基本 CRUD 和缺失语义。
- JSON vector 往返。
- patch 结果。
- secret hash 更新。
- seed guard。
- 基本 keyword/status/pagination。

不能要求三个后端对所有 LIKE 输入都完全相同。Contract helper 只包含双方言共有、已确认的普通输入行为；MySQL/PG wildcard、escape、collation 专属行为留在方言 SQL 测试中。

MySQL 和 PG SQL Contract 应在独立测试库运行，保留独立 schema 生命周期；不引入共享库 TRUNCATE、PG template 或测试数据库复用优化。

## 6. 必须保留的数据库/集成边界

- SQL Store 的真实 CRUD、JSON/JSONB、LIKE、排序、分页、COUNT 和时间戳映射。
- OAuth Client 与实际 token authentication/credential verification 的集成路径（若其他现有测试覆盖，不移动到 InMemory）。
- Service JWT Grant 与 audit 原子性/并发用例。
- migration、bootstrap、seed 的真实 DB 行为。
- 所有未列入 OAuth Client 纵切的现有 Token Service 测试。

## 7. 验收标准

### 代码与行为
- [ ] 只新增 OAuthClientStore，不扩大 TokenStore。
- [ ] SQL 语句、谓词、参数顺序、排序、分页边界、affected rows 与原实现一致。
- [ ] public service 函数签名和 route 行为不变。
- [ ] seed 不新增事务或并发保证。
- [ ] update 不新增锁/乐观并发；保留当前 read-modify-write 语义。
- [ ] reset_secret 明文只在 service 层产生和返回。
- [ ] InMemory 不执行磁盘/数据库/网络 IO。
- [ ] 不删除、忽略或弱化既有断言。

### 测试
- [ ] InMemory L2 target 在无 DB 环境运行。
- [ ] MySQL Contract 全绿。
- [ ] PostgreSQL Contract 全绿（不能因缺少 TEST_PG_URL 静默 skip；CI 必须实际提供 PG）。
- [ ] LIKE 方言差异有明确测试与文档，不把 InMemory 结果当 SQL 证明。
- [ ] cargo fmt --check、相关 clippy、token-service 默认测试通过。
- [ ] 记录改造前后用例数、分层变化与同环境 Pass 1/Pass 2 墙钟；实测与估算分开。
- [ ] 全量 Token Service 及相关 dialect matrix 验证通过。

## 8. 风险与回滚

| 风险 | 控制措施 |
|---|---|
| SQL 迁移细节漂移 | 对照原函数逐句迁移；SQL Contract 覆盖各操作 |
| LIKE wildcard/collation 不一致 | InMemory 明确边界；MySQL/PG 专属测试保留 |
| JSON/JSONB 参数类型问题 | 两个方言分别做真实往返测试 |
| seed 语义被增强 | 保留 COUNT guard + 顺序 insert，不增加事务 |
| update 并发行为变化 | 保留 read-modify-write，不引入锁或版本字段 |
| secret 泄漏到 Store/list | Store 只接收 hash 更新；list 返回 ClientView，不含 hash |
| test-kit 污染生产 API | 按现有 cfg(any(test, feature = "test-kit")) 门控 |
| 误删原测试 | 用例映射表逐条对应旧断言；合并前审查测试数量与断言维度 |

回滚方式：整个实现独立分支/PR；若 SQL Contract 或业务行为回归，直接关闭/回退该 PR。不得通过降低测试断言或跳过 PG 来“修绿”。

## 9. 后续工作顺序

1. 独立复审本 Stage-A 三份文档。
2. 复审通过后，创建 WP-1C-03 实施任务分支。
3. 先实现 trait + SQL wrapper，确认生产行为零差异。
4. 加 InMemory + L2 测试。
5. 拆分原 SQL 测试为 Contract + 方言专属验证。
6. MySQL/PG/全量 token-service 验证。
7. 交付后再评估 WP-1C-04，不与本任务并行。
