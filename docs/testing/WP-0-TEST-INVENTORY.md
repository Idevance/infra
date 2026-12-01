# WP-0 全仓测试清单（Test Inventory）

> 实际测量结果（除注明"静态分析"处）。基线 commit：`8381301b`（PR #48 合并点，main）。
> 生成工具：`node scripts/test-inventory.js`（PR #48 交付脚本，本次修复 2 个跨平台解析缺陷，见 §5）。
> 原始数据：`artifacts/test-inventory/inventory-run{1,2}.json`、`summary-run1.md`。

## 1. 总量（实际测量）

| 口径 | 数量 | 说明 |
|---|---:|---|
| Cargo workspace packages | 32 | 18 libs + 8 services + 6 Rust SDK |
| Cargo test targets | 194 | lib×30 + bin×20 + 集成测试×144 |
| Rust unit test cases | 338 | `unittests`（lib/bin 内嵌） |
| Rust integration test cases | 782 | `tests/*.rs` 集成二进制 |
| Rust doc test cases | 10 | `Doc-tests` |
| **Rust 发现总数** | **1130** | 338 + 782 + 10 |
| Rust ignored（inventory parser） | 0 | `--list` 解析器未单独识别 ignored 标记；不得解释为仓库没有 ignored tests。执行基线记录 3 ignored（2 个 `#[ignore]` + 1 个需外部库的 notification 测试） |
| JS/TS test files | 23 | **文件数，非用例数**；实测 227 可执行 + 7 因 fixture 缺失不可执行（§5），不可执行项不得计入通过数 |
| Java test files | 11 | sdk/java 本轮执行 30；examples/java8-webapi 另有 5 个声明用例但本轮未执行；静态总量 35，不等于本轮执行量 |
| E2E source files | 8 | 1 runner + 14 YAML suite；用例约 245（静态分析 YAML 条目口径） |
| k6 load scripts | 9 | tests/load/，不在任何 CI |
| Cargo bench / doctest 块 | 0 | 无 benches/、无 criterion；doctest 代码块全仓为 0 |

交叉验证：源码 grep `#[test]|#[tokio::test]` 属性共 1210 处 > 实测 1130。差值来源：`--features postgres` 门控的 PG 臂用例不在默认 features 清单（PG 臂单独执行验证另有 214 条）、若干属 bin target 的属性在 --list 口径下合并计数。**以 libtest --list 输出为准。**

## 2. 三次发现耗时（实际测量）

| Run | Run set A (ms) | Run set B (ms) | 口径 |
|---:|---:|---:|---|
| 1 | 10 129 | 9 799 | 全热缓存（test targets 已编译） |
| 2 | 9 708 | 9 739 | 热缓存 |
| 3 | 9 833 | 9 831 | 热缓存（此轮输出被解析为清单） |

- 两次运行的清单**逐 target 完全一致**（可重复性验证通过）。
- 每轮 ~10s 的构成：`cargo metadata`（秒级）+ 194 个测试二进制逐个被 harness 以 `--list` 模式执行（每个 ~40-60ms，Windows 进程启动为主）。
- **冷编译口径**：全新 `CARGO_TARGET_DIR` 全量编译 194 targets + 全部依赖 ≈ **19 分 32 秒**（-j4，5 段累计：2m34s + 1m56s + 8m47s + 5m18s + 57s；机器见 PERFORMANCE-BASELINE §1）。此为发现前置成本；CI（rust-cache 命中）介于两者之间。

## 3. 分语言/框架清单

### 3.1 Rust（1130，实测逐 target 见 artifacts/execution-baseline-ALL.csv）

| 包 | unit(lib/bin) | integration(test) | doc | 备注 |
|---|---:|---:|---:|---|
| token_service | 126+4bin | 255（默认臂 203 + PG 门控 52） | 10 | 30 test targets，最大服务 |
| iam_service | 36 | 88（默认臂 76 + PG 12） | 0 | 16 test targets |
| notification_service | 28+38bin | 66（默认臂 57 + PG 9） | 0 | bin 内嵌 38 例易被忽视 |
| api_gateway | 32+3bin | 57 | 0 | 无 DB 依赖 |
| file_service | 1 | 44（默认臂 35 + PG 9） | 0 | |
| prue_backend | 8 | 15（默认臂 11 + PG 4） | 0 | SQLite 内存臂 6 例 |
| audit_service | 4 | 5 | 0 | login_risk 需 RabbitMQ 容器 |
| iam_outbox_publisher | 0 | 0 | 0 | 仅 bin target，无测试 |
| digua_common_db | 13 | 79（PG/SQLite 臂 env+feature 门控） | 0 | 双方言矩阵核心 |
| digua_common_event | 0 | 35 | 0 | testcontainers 依赖 13 例 |
| 其余 16 个 libs | ~110 | ~130 | 0 | 以 L1 纯逻辑为主 |
| 6 个 Rust SDK | 3 | 92 | 0 | wiremock/TCP fake |

### 3.2 JS/TS（实测 227 可执行用例）

| 套件 | 框架 | 用例 | 实测 Duration |
|---|---|---:|---|
| packages/cli/test/*.test.js ×9 | node:test | 87 | 408 ms |
| scripts/check-db-naming.test.js | node:test | 27 | 71 ms |
| scripts/update-image-env.test.js | node:test | 11 | 80 ms |
| scripts/check-pg-migrations.test.js | node:test | (7) | **不可执行**（fixture 缺失，§5） |
| packages/@digua/http client.test.ts | vitest | 15 | 3.30 s |
| sdk/iam-services ×5 | vitest | 55 | 1.15 s |
| sdk/audit-services | vitest | 9 | 3.06 s |
| sdk/file-services | vitest | 10 | 2.97 s |
| sdk/notification-services | vitest | 6 | 1.01 s |
| sdk/prue-services | vitest | 7 | 1.00 s |

### 3.3 Java（JUnit 5）

sdk/java 8 模块 30 `@Test`：common 4、digua-http-client 6、notification-sdk 11、token-client 5、token-user 1、user-client 1、user-user 2。examples/java8-webapi 另有 5（本次未执行）。实测 `mvn test`：BUILD SUCCESS，Total time 8.4 s。

### 3.4 E2E / Load（静态分析口径，未执行）

- tests/e2e：vitest + supertest + 14 个 YAML suite（约 245 用例）。前置条件：全栈 compose（api-gateway:3000 + 全部服务 + MySQL）+ globalSetup 会**重置并重种子数据库**。本机未执行（原因与 CI 口径见 PERFORMANCE-BASELINE §6）。
- tests/load：9 个 k6 脚本，不在任何 CI。

## 4. 分类正确性核对（脚本口径）

- Rust unit/integration/doc 三分类由 libtest `Running unittests|tests` / `Doc-tests` 行驱动，本次修复后逐 target 归属正确（81→193 executables 全解析）。
- JS/TS、Java、E2E 仅统计源文件数量（脚本内 `counts_are_source_files_not_test_cases: true`），文件数与用例数在本文档分开呈现，未混淆。

## 5. 发现异常报告（全部为实测发现）

| # | 异常 | 影响 | 处置 |
|---|---|---|---|
| 1 | `scripts/test-inventory.js` win32 分支 stdout/stderr 分离捕获后拼接，libtest 列表行（stdout）先于 `Running` 头行（stderr）→ 解析恒为 0 | Windows 本地清单不可用 | **已修**（cmd 层 2>&1 合并，1 行） |
| 2 | 同脚本 `Running (unittests|tests|doctests)\s+` 正则要求 kind 后有空白，集成测试行实为 `Running tests\foo.rs (...)`（无空白）→ **782 条集成用例跨平台全部丢失**（Linux 的 `tests/foo.rs` 同样失配，CI 清单亦为残缺） | 清单覆盖仅 31% | **已修**（正则重写，Linux/Windows 双验证） |
| 3 | testcontainers 本机不可用（`CreateContainer(Os { code: 53 })` 找不到网络路径） | 7 targets 红：common_event 6（consumer_redelivery/enqueue_writes_trace_id/ephemeral_subscribe/outbox_repo/perm_epoch/rabbit_integration）+ audit login_risk | 环境事实，非测试缺陷；CI 容器内可跑 |
| 4 | `libs/common-config/tests/provider_test.rs` 需 `config-service` feature——该 feature 引用的 config-service 已随服务移除，target 成死目标 | 计入 194 但任何 profile 无法编译 | 记录；建议 WP-1 清理（不入库改动本轮不做） |
| 5 | `scripts/check-pg-migrations.test.js`（7 用例）依赖 `scripts/fixtures/pg-sql-corpus.sql`——文件不存在，任何环境无法执行；CI 无 job 跑 `test:scripts` 全集故未暴露 | 测试存在=虚设 | 记录，待补 fixture 或删用例（需 owner 裁决） |
| 6 | `services/token-service/package.json` 的 `test` 指向不存在的 `scripts/run-cargo-test.js` → `pnpm -r run test` 必失败（MODULE_NOT_FOUND） | JS 递归测试链路损坏 | 记录，待修（token-service 为 Rust 目录，不应留在 pnpm workspace 的 test 链） |
| 7 | 多个 lib/bin target 的 pass1 首跑出现 22-45s 异常（audit lib 31.5s、file lib 29.5s、ntf lib 25.8s、iam_outbox_publisher bin 25.4s，pass2 全部 <600ms 且用例数为 0 或个位数） | pass1 口径含首跑加载噪声（Windows Defender 实时扫描新二进制嫌疑） | 已在基线文档标注；比较性能时以 pass2 为准 |
| 8 | 测量脚本 `--lib` 后误传 target 名被 cargo 当测试名过滤器（0 用例） | 测量工具缺陷 | **已修**（measure-layers.js） |

## 6. 复现方式

```bash
# 清单（3 次发现计时 + JSON/MD 产物到 artifacts/test-inventory/）
node scripts/test-inventory.js

# 逐 target 执行基线（串行；env 按本机共享 infra）
TEST_MYSQL_HOST=127.0.0.1 TEST_MYSQL_PORT=33306 \
REDIS_URL=redis://127.0.0.1:36379 \
TEST_PG_URL=postgres://postgres:coder@127.0.0.1:5434/coder \
CARGO_BUILD_JOBS=4 \
node docs/testing/artifacts/measure-layers.js --passes 2 --filter <pkg>

# PG 臂
node docs/testing/artifacts/measure-layers.js --passes 1 --filter pg_ --features postgres

# 汇总
node docs/testing/artifacts/aggregate-baselines.js
```

> 机器与编译/执行参数：见 `WP-0-PERFORMANCE-BASELINE.md` §1。
