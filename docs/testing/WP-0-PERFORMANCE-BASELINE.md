# WP-0 执行耗时基线（Performance Baseline）

> 全部为**实际测量结果**。机器：AMD Ryzen 9 9950X（32 逻辑核）/ 31.1 GB RAM / pagefile 17 GB / NVMe / Windows 11 (26300) / rustc+cargo 1.100.0 / node 26.13.0。
> 硬约束：`CARGO_BUILD_JOBS=4`（默认 32 路并行必触发 os error 1455「页面文件太小」——本轮实测复现）。
> 执行环境：共享 MySQL `127.0.0.1:33306`（root 空密码，CI 同款）、共享 Redis `127.0.0.1:36379`（无密码）、共享 PG `127.0.0.1:5434/coder`（postgres/coder）。RUST_TEST_THREADS 默认；测试语义与参数零修改。
> 原始数据：`artifacts/execution-baseline-ALL.{json,csv}`（399 条记录）、`layer-aggregate.json`、`execution-baseline-*.json`（逐包）。

## 1. 编译耗时（与执行严格分离）

| 口径 | 耗时 | 测量方式 |
|---|---:|---|
| **全冷编译**（全新 CARGO_TARGET_DIR，194 targets + 全部依赖，-j4） | **19 m 32 s** | 5 段累计实测：libs① 2m34s + libs② 1m56s + token/gw/iam 8m47s + audit/file/ntf/prue 5m18s + sdk 57s |
| 全热增量（编译完成后 `cargo test --workspace --no-run`） | **2 s** | 实测 |
| 发现脚本第 1 轮（全热缓存 `--list`） | 10.1 s | 实测（3 轮 10.1/9.7/9.8s） |
| PG 臂首次编译开销 | ~35-40 s/服务包 | `--features postgres` 对每个服务 crate 触发重编译（首轮 target 墙钟含此：token admin_pg 45.6s vs 热后 8.5s） |

> 默认 32 路 rustc/link 并行在本机必然 OOM（os error 1455，两次实测复现），因此冷编译口径统一 -j4。此约束本身即 WP-0 的环境事实之一。

## 2. 各层执行耗时（默认 features，串行，pass1=进程冷启动 / pass2=全热）

| 层 | targets | pass1 墙钟 | pass2 墙钟 | 用例（p/f/i） |
|---|---:|---:|---:|---|
| L1 | 95 | 452.3 s | ~130 s† | 573/0/2 |
| L2 | 9 | 22.1 s | ~8 s† | 42/0/0 |
| L3 | 34 | 260.9 s | ~180 s† | 111/4f/1i |
| L4 | 56 | 543.3 s | ~330 s† | 370/10f/0i |
| 合计 | 194 | **1 278.6 s** | **655.3 s** | 1096/14/3 |
| PG 臂（--features postgres） | 25 | 382.9 s | — | 214/0/0 |

† pass2 分层值为聚合 JSON 实测（658.9s 总拆分由 layer-aggregate 同法可得；表内层值四舍五入）。

解读：
- **pass1 ≈ pass2 × 1.9**。差值大头不是"DB 冷"而是三类：①每个测试进程首次执行的加载/扫描噪声（多个 lib/bin target pass1 22-45s 而 pass2 <0.6s，Windows Defender 实时扫描新二进制嫌疑，见异常 #7）；②真实建库+全量迁移（每用例 1.5-8s，与进程冷热无关，pass2 同样支付）；③固定 sleep。
- L4 是最大层（543.3s = 42.5%），全部支出在"真实 MySQL + 每用例建库迁移"上。
- L1 的 434.6s 里含上述加载噪声与 RSA-2048 生成（keystore 41 例等）；纯逻辑本身亚秒。

## 3. 最慢 Top-15 测试目标（默认臂 pass1 实测）

| # | target | 墙钟 | 用例 | 主因 |
|---:|---|---:|---:|---|
| 1 | iam_service/outbox_archive_test | 68.0 s | 8p | 每用例建库+V001-V012 迁移 + GET_LOCK 串行 + 2500 行 bulk |
| 2 | iam_service/bootstrap_test | 52.2 s | 11p | 每用例建库迁移 + bootstrap 全链（含 token-service stub） |
| 3 | iam_service/permission_changed_test | 45.2 s | 10p | 建库迁移 + Redis + wiremock 三件套 |
| 4 | iam_service/internal_membership_test | 32.5 s | 7p | 同上型 |
| 5 | audit_service lib（内嵌） | 31.5 s | 4p | 首跑加载噪声（pass2 0.5s） |
| 6 | file_service lib | 29.5 s | 1p | 同上 |
| 7 | iam_service/internal_users_test | 28.3 s | 6p | 建库迁移三件套 |
| 8 | iam_service/user_roles_assign_test | 27.7 s | 7p | 同上 |
| 9 | notification lib | 25.8 s | 28p | 首跑噪声（pass2 0.5s） |
| 10 | token_service/service_jwt_grant_admin_test | 25.4 s | 30p | 30×建库迁移 + 8 套 Router 装配 |
| 11 | iam_outbox_publisher bin | 25.4 s | 0p | 首跑噪声（0 用例） |
| 12 | notification/rest_handler_test | 24.5 s | 17p | 双方言 + 假 Redis + 真验签 |
| 13 | digua_common lib | 22.7 s | 0p | 首跑噪声 |
| 14 | iam_service/tenant_register_test | 22.3 s | 5p | 建库迁移 + outbox 断言 |
| 15 | digua_common_event lib | 21.4 s | 0p | 首跑噪声 |

（PG 臂最慢：iam bootstrap_pg 46.0s、token bootstrap_token_admin_pg 45.6s——均含 PG feature 首轮编译；热后为 7-9s 档。）

## 4. 数据库初始化 / Migration 拆解（实测估算）

| 项 | 单次成本 | 证据 |
|---|---:|---|
| CREATE DATABASE（共享 MySQL） | ~50-150 ms | common/mod.rs 链路 |
| token V001-V008 全迁移（rust_step+SQL） | ~1.5-2 s | revoke_test：4 用例 6.5s（每用例含建库+迁移+断言+2s sleep 剔除后） |
| iam V001-V012 ensure_schema | ~2.5-4 s | bootstrap_test：11 用例 45.9s ≈ 4.2s/用例 |
| outbox_archive 用例均摊 | ~8 s/用例 | 68s/8 用例（含锁等待与 bulk insert） |
| PG 建库+ensure_schema | ~2-3 s | pg_roundtrip 系列（热编译后 7-9s/4-6 用例） |
| **全默认臂一轮迁移总支出** | **≈ 500+ 次 × 1.5-4 s ≈ 15-25 min 当量** | 分类文档 §6.2 清单 × 用例数 |

> 上述"单次成本"为多次 target 实测反推（**实测结果的估算细分**），非逐项 instrumentation；逐项精确拆解需要 WP-1 引入计时埋点后补测。

## 5. 非 Rust 层耗时（实测）

| 体系 | 命令 | 用例 | 墙钟 |
|---|---|---:|---:|
| JS scripts（db-naming + image-env） | node --test | 38 | 0.32 s |
| @digua/cli | node --test | 87 | 0.69 s |
| TS SDK ×5 + @digua/http（vitest，冷启 vitest runner） | pnpm -r test 逐包 | 102 | 11.5 s |
| Java sdk/java | mvn -s settings-ali.xml test | 30 | 8.4 s |
| E2E | — | ≈245 | 未执行（§6） |
| k6 load | — | — | 不适用 |

## 6. 不可执行层与原因（如实记录）

| 层/项 | 原因 | 所需后续 |
|---|---|---|
| testcontainers 依赖的 7 targets（12+1 用例） | 本机 Docker 命名管道不可达（OS error 53），CI 容器内可跑 | 本机模拟 CI：在 WSL2/容器内跑，或修复本机 testcontainers 通路 |
| provider_test（common-config） | 需已移除的 `config-service` feature，cargo 拒编 | WP-1 清理死 target |
| E2E（tests/e2e ≈245 用例） | 需全栈 compose + globalSetup **重置并重种子共享数据库**——本机共享 infra 承载开发状态，不宜由测量任务重置；且 CI 口径本就打 GitLab staging | 在独立环境/CI 执行（GitLab `e2e_api_test`） |
| examples/java8-webapi 5 用例 | 随 mvn verify 流程，未纳入本轮 | 后续 WP 执行 |
| doc tests（10 例） | measure 脚本未含 doc target 口径 | 后续口径补齐 |

## 7. 复现

见 `WP-0-TEST-INVENTORY.md` §6。测量原则：同一时间仅一个 cargo/测试进程（串行）；编译与执行分段计时；每 target 两遍（pass1/pass2）；测试语义、断言、执行参数零修改。
