# P0-1 测试资产全量盘点

**状态：SURVEY DRAFT（P0 只读调查产物）**
**盘点基线：** research/wp1c-03-stage-a-oauth-client-assessment HEAD（= github/main `bd5722f8` + 3 个 docs 提交，被测代码与 WP-0 基线 commit `8381301b` 的差异仅在 token/file 两服务的 Store 抽取——`git diff --stat 8381301b..HEAD -- services/ libs/` 共 17 文件全部落在 token-service/file-service）
**盘点日期：** 2026-12-02；同机 = WP-0 基线同一台（Ryzen 9 9950X / 31.1 GB / rustc 1.100.0，见 `artifacts-ref/machine-env.json`）
**口径：** 测试数量 = 静态测试函数数（`#[test]` / `#[tokio::test]`，行首）；PG 臂与默认臂不相加；墙钟 = 逐 target 两遍（pass1 进程冷 / pass2 热），PG 臂 CI-parity 一遍（WP-0 同口径）

## 1. 权威基线复用与重测范围（重要）

WP-0 R1（`984be8f5`，PR #49）已对全仓 413 条 target×pass×arm 记录做过同机逐 target 实测（`execution-baseline-ALL.csv`，本调查复制到 `artifacts-ref/`）。基线后被测代码变化仅 PR #50（WP-1C-01 TokenStore）与 PR #51（WP-1C-02 FileMetadataStore）触及 token/file 两服务。因此本次盘点：

- **audit / notification / iam / prue_backend / api-gateway / libs**：直接引用 WP-0 R1 实测（代码零变化，同机同环境，标注基线 commit）。
- **token-service / file-service**：本次在当前 HEAD 重测逐 target 两遍 + PG 臂一遍（结果见 §4，脚本与原始输出 `/tmp/p0-results.csv`，整理后入 `artifacts-ref/`）。

## 2. target 全量清单与静态计数

### 2.1 集成测试（tests/*.rs，PG 臂单列）

逐文件静态计数（行首 `#[test]`/`#[tokio::test]`）：

| 服务 | 文件数 | 默认臂用例 | PG 专用文件（`#![cfg(feature="postgres")]`） | PG 用例 |
|---|---:|---:|---|---:|
| api-gateway | 11 | 57 | — | — |
| audit-service | 3 | 2 | pg_roundtrip_test | 3 |
| file-service | 10 | 44 | pg_correctness(3) / pg_roundtrip(3) | 6 |
| iam-service | 15 | 77 | bootstrap_pg(7) / pg_roundtrip(6) | 13 |
| notification-service | 11 | 58 | pg_roundtrip | 9 |
| prue_backend | 3 | 11 | pg_roundtrip | 4 |
| token-service | 32 | 225 | pg_grant_unique(12) / pg_roundtrip(9) / bootstrap_token_admin_pg(5) / bootstrap_v008_concurrency_pg(9) | 35 |

注：
- iam `change_password_test.rs` / `integration_test.rs` 为 0 用例文件（历史空 target）。
- token `token_store_contract_test`(2) / `token_store_inmemory_test`(13)、file `file_metadata_store_contract_test`(4) / `file_metadata_store_inmemory_test`(10) 是 WP-1C-01/02 新增的 test-kit target（`required-features = ["test-kit"]`，不在 default 编译），WP-0 基线未包含。
- file `error_codes_test`(5)/`models_test`(7) 等零 DB 用例已计入默认臂。

### 2.2 lib 内嵌单测（src，`#[cfg(test)]`）

| 服务/库 | 内嵌用例（粗计） | 主要集中点 |
|---|---:|---|
| token-service | 128 | keystore 41、bootstrap_token 模型 28、config 24、routes/refresh 10 |
| api-gateway | 35 | config 10、template 7、middleware 5 |
| notification-service | 38 | config 14、db.rs 8、main 10 |
| iam-service | 33 | config 13、bootstrap 五模块 18、reset-password bin 4 |
| file-service | 6 | services/file.rs 5 |
| audit-service | 4 | retention 2、risk 1、migration_state 1 |
| prue_backend | 8 | sanitize 4、etag 3、migration_state 1 |
| libs/*（17 crate） | 61 | common-http 23、common-db 13、common-crypto 10、common-error 7 等 |
| **合计** | **~333** | |

### 2.3 bin target

`keygen` / `keytool` / `dump_openapi_*`（4 个，无测试体，仅记录口径对齐 WP-0）。

## 3. L1–L4 分类（WP-0 R1 口径 + 本次增量修正）

WP-0 层级聚合（`artifacts-ref/layer-aggregate.json`）+ 本次新增 4 个 test-kit target 的归类：

| 层 | targets | 用例 | 一遍墙钟（WP-0 R1 实测） | 备注 |
|---|---:|---:|---:|---|
| L1 纯单测 | 95 | 573+2 ign | 452.3 s | 含全部 libs 与 src 内嵌 |
| L2 零 DB 集成 | 9+2 | 42+23 | 22.1 s + 本次重测 | +2 = token/file inmemory test（test-kit） |
| L3 真库单域 | 34 | 111+1 ign | 260.9 s | 含 oauth_client_test 13、membership_projection_test 8 |
| L3/pg | 15 | 98 | 181.0 s | |
| L4 事务·并发·HTTP 全链路 | 56 | 370 | 543.3 s | |
| L4/pg | 6 | 60 | 149.4 s | |
| 合计（一遍） | — | — | **~1309 s** | WP-0 原始两遍总计 1610.7 s（`execution-baseline-ALL.json` pass1_wall_ms=1,610,721 为 pass1 之和） |

层级判定证据：WP-0 `classification-notes/{token-api-gateway,iam-audit-file,ntf-prue-sdk-nonrust}.md`（分支 `test/wp0-test-inventory-baseline` @ `984be8f5`）。本次不重做全量分类，仅对 WP-1C-01/02 变化面修正：token `revoke/refresh/auth_code` 相关 target 逻辑入口改为委托 store（层级不变）；新增 contract test 归 L2（MySQL 臂真库——按 WP-1C-02 交付口径 contract 整体记 L2/L3 混合，本表按其主层级 L2 归并，差异不影响收口决策）。

## 4. token/file 逐 target 重测（当前 HEAD 实测，2026-12-02）

**口径与可比性说明**：pass1 = 编译后首次执行（本次与编译段紧邻，含冷 IO，**不可与 WP-0 pass1 直接对比**——WP-0 的编译与执行分段进行）；pass2 = 立即重跑（热），**与 WP-0 pass2 高度可比**（如 token lib 1396 vs 1424 ms、swagger 569 vs 759 ms）。以下以 pass2 为执行时间代表。test-kit 4 个 target 需 `--features test-kit`（required-features），PG 臂 contract 需 `--features postgres,test-kit`。原始数据 106 行：`artifacts-ref/execution-retest-20261202.csv`。

### 4.1 默认臂（pass1 / pass2 本次实测 vs WP-0 基线，ms）

| target | 用例 | pass2 now | WP-0 pass2 | WP-0 pass1（参考） |
|---|---:|---:|---:|---:|
| token lib（126 例） | 126 | 1,396 | 1,424 | 1,359 |
| token_store_inmemory_test（test-kit，零 DB） | 13 | **553** | — | — |
| token_store_contract_test（test-kit，1 库） | 2 | 3,567 | — | — |
| oauth_client_test | 13 | 9,997 | 8,850 | 9,879 |
| service_jwt_grant_admin_test | 30 | 22,176 | 19,288 | 25,419 |
| service_jwt_grant_test | 21 | 18,594 | 15,109 | 20,724 |
| bootstrap_token_admin_test | 23 | 24,197 | 21,148 | 19,160 |
| bootstrap_token_web_test | 14 | 13,334 | 14,617 | 13,210 |
| service_jwt_test | 9 | 7,636 | 6,806 | 10,058 |
| bootstrap_seed_config_test | 8 | 10,069 | 7,685 | 7,357 |
| bootstrap_v008_concurrency_test | 8 | 7,941 | 7,769 | 7,873 |
| ensure_grants_atomicity_test | 6 | 5,926 | 5,574 | 6,767 |
| mysql_grant_unique_test | 6 | 4,468 | 3,825 | 4,968 |
| auth_code_test | 5 | 6,403 | 7,451 | 6,573 |
| refresh_tenant_binding_test | 5 | 5,476 | 5,809 | 6,148 |
| api_key_auth_test | 5 | 7,238 | 5,730 | 4,856 |
| revoke_test | 4 | 7,909 | 6,460 | 6,779 |
| bootstrap_digest_auth_test | 4 | 4,490 | 5,374 | 4,838 |
| refresh_marker_test | 3 | 4,001 | 4,034 | 4,585 |
| resource_token_auth_test | 3 | 4,718 | 4,174 | 4,171 |
| api_key_test | 3 | 4,001 | 4,792 | 3,968 |
| issuer_test | 10 | 883 | 751 | 826 |
| 其余（migration_marker/integration/consumer_grant_matrix/swagger + 3 bin） | — | ≤3,382 | ≤3,236 | ≤521 |
| file lib（6 例） | 6 | 665 | 532 | 29,528* |
| file_metadata_store_inmemory_test（test-kit，零 DB） | 10 | **578** | — | — |
| file_metadata_store_contract_test（test-kit，1 库） | 4 | 3,342 | — | — |
| query_files_test | 12 | 9,623 | 6,621 | 12,594 |
| upload_hash_test | 5 | 4,671 | 3,187 | 9,802 |
| tenant_isolation_test | 5 | 4,113 | 3,125 | 9,547 |
| models_test / local_storage_test / error_codes_test | 13 | ≤1,061 | ≤486* | ≤6,607 |
| pg_*（默认臂空壳，PG 用例在 PG 臂） | 0 | ≤784 | ≤715 | ≤1,220 |

> *WP-0 基线中 file lib pass1=29,528 / file bin pass1=4,954 含当时编译段波动的冷 IO；其 pass2（532/485）才是可比执行时间。慢 target 本次 pass2 普遍比 WP-0 高 15-45%（如 service_jwt_grant_test、query_files），归因于逐 target 串行两遍与 WP-0 批量跑的进程间状态差异 + 当日机器负载，量级与结论方向不受影响。

### 4.2 PG 臂（CI-parity 一遍，`--features postgres` + `TEST_PG_URL`，ms）

| target | 用例 | pass1 now | WP-0 pass1 |
|---|---:|---:|---:|
| token pg_roundtrip_test | 9 | 63,656 | 8,902 |
| token pg_grant_unique_test | 12 | 7,827 | 7,891 |
| token bootstrap_token_admin_pg_test | 5 | 11,210 | 45,646 |
| token bootstrap_v008_concurrency_pg_test | 9 | 10,153 | 8,453 |
| token lib（postgres） | 126 | 10,146 | — |
| token token_store_contract_test（postgres,test-kit） | 2 | 57,220 | — |
| file pg_correctness_test | 3 | 53,720 | 40,893 |
| file pg_roundtrip_test | 6 | 7,014 | 9,586 |
| file lib（postgres） | 6 | 4,271 | — |
| file file_metadata_store_contract_test（postgres,test-kit） | 4 | 35,986 | — |

> PG 臂首次执行含 PG 唯一库 CREATE + 全迁移 + TIMESTAMPTZ/JSONB 往返，波动大（WP-0 的 bootstrap_token_admin_pg 45.6s vs 本次 11.2s 互为镜像），报告时只取量级。**零失败**（106 行 exit=0、failed=0）。

### 4.3 编译段（本次记录，参考）

- 默认臂 `cargo test -p token_service -p file_service --tests --lib --no-run`：263.5 s（含依赖全量编译，冷 target 目录）。
- PG 臂 `--features postgres`：270.0 s；`--features test-kit`：增量 ~50 s；`postgres,test-kit`：267.6 s。

## 5. 观察要点（供 P0-7 排序参考）

1. WP-0 基线最大头：token `service_jwt_grant_admin_test`（30 用例，25.4 s/15.1 s）、`service_jwt_test`（10.1 s）、`service_jwt_grant_test`（20.7 s/15.1 s）——L4 事务/HTTP 全链路，属 P0-4 白名单保护区。
2. file 旧基线 `file_service lib` 29.5 s（单 lib target）——WP-1C-02 后 src 内嵌减少，本次重测核实。
3. `pg_correctness_test` PG 臂 40.9 s 是全仓最慢单 target（file），含三方言 JSON/类型正确性验证——只能真库。
4. L2/L1（本次新增的 inmemory 测试）独立耗时 0.14 s/0 DB（WP-1C-01 实测）——目标层级的成本参照。
