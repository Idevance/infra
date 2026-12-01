# WP-1C-01 性能对比与最终交付报告

## 1. 交付汇总表

| 项目 | 结果 |
|---|---|
| 原有测试数量 | 332（`lib` 126 + 原有 integration tests 206；其中本次纵切直接相关的 MySQL 用例 12：`revoke_test` 4 + `refresh_marker_test` 3 + `auth_code_test` 5） |
| 新增 InMemory 测试数量 | 14（`token_store_inmemory_test` 13 + `token_store_contract_test::contract_inmemory_token_store` 1） |
| MySQL 测试数量 | 195（原有 MySQL integration tests 194 + 新增双实现契约 MySQL 用例 1；另非 DB 集成测试 `issuer_test` 10 + `swagger_test` 2） |
| 通过 / 失败 / ignored | 347 passed / 0 failed / 0 ignored（默认 feature 332/0/0 + `--features test-kit` 新增 15/0/0） |
| 默认臂耗时 | 232.10s（`token_service` 默认 feature 全量测试执行耗时，不含编译；保留全部原有 MySQL 测试） |
| InMemory 耗时 | 0.14s（`token_store_inmemory_test` 13 用例，0 次建库、0 次迁移、0 次 sleep） |
| MySQL 耗时 | 228.17s（原有全部 MySQL targets）；其中与本次纵切直接相关的 3 个 MySQL targets（12 用例）耗时 17.70s；`token_store_contract_test`（含 1 次 MySQL 建库）耗时 2.36s |
| 数据库初始化次数 | InMemory 路径：0 次；原有 3 个 MySQL targets：12 次（每用例独立建库 + V001~V008 迁移）；双实现契约测试：1 次 |
| 是否改变生产行为 | 否（SQL 语句、错误语义、事务/并发边界、API 路由与 OpenAPI 均零变化；`test-kit` 不在 `default` feature） |
| 是否有覆盖率下降 | 否（原有 332 个测试 100% 保留并通过，净增 15 个 L2/契约用例） |

## 2. 性能对比（与 WP-0 基线对照）

### 2.1 关键区分（严格按 WP-1C-01 要求）

- **新增 L2 覆盖**：新增 13 个纯内存业务测试（0.14s）+ 2 个双实现契约测试（2.36s），验证了 `revoke`、`refresh_marker`、`auth_code` 业务逻辑可在 **0.14s**、**0 次数据库初始化**、**0 次 `sleep`** 下完成完整验证（对比同等 12 个 MySQL 用例耗时 **17.70s** + 12 次建库迁移，单点执行速度提升 **~126x**）。
- **默认臂耗时说明**：由于本阶段**完整保留**了原有全部 MySQL 测试且未将其移出默认执行路径，默认臂总耗时（232.10s）**不宣称**已获得默认臂整体提速；本纵切交付的是解耦可行性验证与零 DB 业务测试能力，为后续分层执行策略提供基础。

### 2.2 `token_service` 逐 target 实测耗时（共享 MySQL `127.0.0.1:33306`，`RUST_TEST_THREADS=4`）

| Target | 用例数 | 结果 | 耗时 | DB 依赖 |
|---|---:|---|---:|---|
| `lib` (unittests) | 126 | 126 ok | 3.70s | 无（L1） |
| `token_store_inmemory_test` (`--features test-kit`) | 13 | 13 ok | **0.14s** | **无（L2 纯内存）** |
| `token_store_contract_test` (`--features test-kit`) | 2 | 2 ok | 2.36s | 1 InMemory + 1 MySQL |
| `revoke_test` | 4 | 4 ok | 5.08s | MySQL（4 次建库，含 2s sleep） |
| `refresh_marker_test` | 3 | 3 ok | 3.62s | MySQL（3 次建库） |
| `auth_code_test` | 5 | 5 ok | 9.00s | MySQL（5 次建库，含 2s sleep） |
| `issuer_test` | 10 | 10 ok | 0.23s | 无 |
| `swagger_test` | 2 | 2 ok | 0.00s | 无 |
| 其余 19 个 MySQL integration targets | 182 | 182 ok | 210.47s | MySQL（全部保留，未改动） |

### 2.3 仍然依赖真实 MySQL 的测试边界

以下测试明确继续依赖真实 MySQL（不改为 Mock）：
- `revoke_test`、`refresh_marker_test`、`auth_code_test`（验证真实 SQL CRUD、唯一约束、`NOW()` 时钟语义与数据库并发竞争）；
- `token_store_contract_test::contract_mysql_token_store`（验证 `SqlTokenStore` 与 `InMemoryTokenStore` 行为一致）；
- 其余 19 个 MySQL 集成测试（`oauth_client`、`bootstrap_token`、`service_jwt_grant`、迁移与原子性测试等）。

## 3. 回归与门禁证据

- `cargo test -p token_service`（默认 feature + 共享 MySQL）：332 passed / 0 failed / 0 ignored
- `cargo test -p token_service --features test-kit --test token_store_inmemory_test`（无任何 DB 环境变量）：13 passed / 0 failed / 0 ignored（0.14s）
- `cargo test -p token_service --features test-kit --test token_store_contract_test`（共享 MySQL）：2 passed / 0 failed / 0 ignored（2.36s）
- `cargo fmt --check`：通过
- `cargo clippy -p token_service --all-targets --features test-kit -- -D warnings`：通过
- `cargo check -p token_service --no-default-features --features postgres --tests`：通过
- 仓库门禁：`check-service-standard.js`、`check-spec.js`、`contracts-gen.js --check`、`check-db-naming.js` 全部通过
