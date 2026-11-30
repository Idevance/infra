# WP-LMMS-FILE-SERVICE-CORRECTNESS-FIX1-R1 交付报告

## 1. 修复前 HEAD

`70afeadac8c5c2007b4c439f5398b69618ccb9d4`

与任务给定一致；PR #33 原 HEAD，分支无未提交的已跟踪修改。

## 2. 修复后 HEAD

| 提交 | SHA | 说明 |
|---|---|---|
| 代码修复 | `8665659d019026729a4c66da88635c6292fcb066` | `fix(file): compute pagination offset in u64 to avoid overflow` |
| 本报告 | 追加提交（见 `git log -1`） | `docs(file): add FIX1-R1 delivery report` |

远端分支 `origin/fix/wp-lmms-file-service-correctness-fix1` 与 PR #33 `headRefOid` 已同步到代码修复提交；历史未改写、未强推。

## 3. 修改文件清单

| 文件 | 变更 |
|---|---|
| `services/file-service/src/services/file.rs` | `offset` 改为 `u64` 宽整数计算，SQL 直接绑定 `i64` |
| `services/file-service/tests/query_files_test.rs` | 新增 2 个分页边界测试（service 层 + HTTP 层） |
| `WP-LMMS-FILE-SERVICE-CORRECTNESS-FIX1-R1-DELIVERY.md` | 本报告 |

未修改 Schema、API 参数/响应类型、租户隔离、filename LIKE 语义、COUNT 查询、上传/下载/删除、presign、错误码。

## 4. 原始问题

`FileService::query_files` 中：

```rust
let page = query.page.unwrap_or(1).max(1);
let size = query.size.unwrap_or(20).clamp(1, 100);
let offset = (page - 1) * size;
```

`page`、`size` 均为 `u32`。当 `page = 4294967295`、`size = 100` 时，`(page - 1) * size` 超出 `u32`：

- Debug 构建 panic（`attempt to multiply with overflow`）；
- Release 构建整数回绕，产生错误（可能极小或负数）的 OFFSET；
- 可通过 HTTP `GET /file/list?page=4294967295&size=100` 触发。

## 5. 修复实现

```rust
// 宽整数计算避免 u32 乘法溢出（HTTP 可传 page=u32::MAX）。
// page >= 1 由上面的 max(1) 保证；saturating_mul 再兜底，
// min(i64::MAX) 保证转 i64 不回绕、不产生负 OFFSET。
let offset = (u64::from(page) - 1)
    .saturating_mul(u64::from(size))
    .min(i64::MAX as u64) as i64;
```

```rust
qb.push(" OFFSET ").push_bind(offset);
```

- `u64::from(page) - 1`：`page` 经 `.max(1)` 保证 ≥ 1，不会下溢；转换为 `u64` 后乘法在 64 位域进行。
- `saturating_mul`：即使未来上限变化也不会回绕。
- `.min(i64::MAX as u64) as i64`：仅保留 `i64` 可表示范围，转换方向由大到小且有上界，不产生负数。
- SQL 直接绑定 `i64`，去掉原先的 `offset as i64`。
- `page`/`size` 的默认值、归一化与 clamp 行为、响应结构、正常分页结果均未改变。

关键位置：`services/file-service/src/services/file.rs:268-275`（offset 计算）、`:315`（SQL 绑定）。

## 6. 最大 page 边界测试结果

新增测试（真实 MySQL 8.0 数据库执行，非 Mock）：

- `services/file-service/tests/query_files_test.rs:362` `service_level_offset_is_wide_integer_safe`
  - page=0, size=20 → page 归一 1，offset 0，返回 7 条；
  - page=1, size=20 → offset 0，返回 7 条；
  - page=2, size=20 → offset 20，超过 7 条 → 空页（若回绕成 0 会错误返回 7 条，故该断言同时验证 offset=20）；
  - page=`u32::MAX`(4294967295), size=100 → 正常执行，`page`/`size` 原样回显，`total=7`，`items` 为空，无 panic、无负数 OFFSET。
- `services/file-service/tests/query_files_test.rs:444` `http_max_page_returns_empty_page_without_panic`
  - HTTP `GET /file/list?page=4294967295&size=100` → `200 OK`，`page=4294967295`，`size=100`，`total=7`，`items=[]`。

| page | size | 预期 | MySQL 实库结果 |
|---:|---:|---|---|
| 0 | 20 | page 归一为 1 | 通过（7 条） |
| 1 | 20 | offset = 0 | 通过（7 条） |
| 2 | 20 | offset = 20 | 通过（空页） |
| 4294967295 | 100 | 不 panic、不回绕、空页 | 通过（200 / total=7 / items=[]） |

## 7. MySQL 测试结果

环境：本机 `fix1-test-mysql` 容器（`mysql:8.0`，127.0.0.1:13306，root 空密码）。

```bash
TEST_MYSQL_HOST=127.0.0.1 TEST_MYSQL_PORT=13306 \
cargo test -p file_service --features mysql
```

| 测试二进制 | 结果 |
|---|---|
| `error_codes_test` | 5 passed |
| `local_storage_test` | 1 passed |
| `models_test` | 7 passed |
| `query_files_test` | 12 passed（含 2 个新增） |
| `tenant_isolation_test` | 5 passed |
| `upload_hash_test` | 5 passed |
| `pg_correctness_test` / `pg_roundtrip_test` | 0（postgres feature 未启用，按 cfg 跳过） |

合计 35 passed，0 failed。新增用例 `service_level_offset_is_wide_integer_safe`、`http_max_page_returns_empty_page_without_panic` 均 ok。

## 8. PostgreSQL 测试结果

环境：本机 `fix1-test-pg` 容器（`postgres:16`，127.0.0.1:15432，`postgres/coder`，db `coder_test`）。

```bash
TEST_PG_URL=postgres://postgres:coder@127.0.0.1:15432/coder_test \
TEST_MYSQL_HOST=127.0.0.1 TEST_MYSQL_PORT=13306 \
cargo test -p file_service --features postgres
```

| 测试二进制 | 结果 |
|---|---|
| `error_codes_test` | 5 passed |
| `local_storage_test` | 1 passed |
| `models_test` | 7 passed |
| `pg_correctness_test` | 3 passed |
| `pg_roundtrip_test` | 6 passed |
| `query_files_test` | 12 passed（含 2 个新增） |
| `tenant_isolation_test` | 5 passed |
| `upload_hash_test` | 5 passed |

合计 44 passed，0 failed。PostgreSQL feature 编译与测试均通过。

## 9. fmt、clippy、CI 与 Repository gates

- `cargo fmt --all -- --check`：exit 0。
- `cargo clippy -p file_service --all-targets --features mysql -- -D warnings`：exit 0。
- `cargo clippy -p file_service --all-targets --features postgres -- -D warnings`：exit 0。
- Repository gates（本地）：
  - `node scripts/check-service-standard.js`：✅ 通过；
  - `node scripts/check-tenant-scope.js`：OK；
  - `node scripts/check-db-naming.js`：PASS；
  - `node scripts/contracts-gen.js --check`：✅ Contracts in sync。
- CI：PR #33 checks 全绿（含 `test-services` MySQL 8、`test-services-postgres (rest)` PostgreSQL 16、`test-logic`、`test-mysql`、`test-postgres`、`test-sqlite`、`generate-and-check`、`Validate release candidate`）。

## 10. Git 推送验证

- 本地 HEAD：`8665659d019026729a4c66da88635c6292fcb066`
- 远端分支 SHA：`8665659d019026729a4c66da88635c6292fcb066`
- PR #33 `headRefOid`：`8665659d019026729a4c66da88635c6292fcb066`
- 提交方式：在 `70afead` 之后追加，未 amend / rebase / force-push。

## 11. PR 当前状态

- PR：#33（https://github.com/luqizheng/lmms/pull/33）
- 状态：Open / Draft，未合并
- 标题：`fix(file): 修复文件租户隔离、查询分页和内容哈希`

## 12. 说明与遗留

- 本次测试使用真实 MySQL 8.0 与 PostgreSQL 16 容器，无 Mock 替代 SQL 执行。
- 极端 `page` 的 offset 在 `u64` 域计算；`min(i64::MAX)` 为防御性上限，正常取值远低于该上限。
- 未处理其他历史问题，未扩大业务范围。
