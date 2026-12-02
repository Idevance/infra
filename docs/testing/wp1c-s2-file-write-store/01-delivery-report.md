# WP-1C-S2 file-service 写路径 Store 收口交付报告

**日期：** 2026-12-02（同日追加 §6：HTTP 层切内存 store）
**分支：** `feat/wp1c-s2-file-write-store`（自 github/main `bd5722f8`）
**Spec：** `docs/superpowers/specs/2026-12-02-wp1c-s2-file-write-store-design.md`
**范围：** `FileMetadataStore` 扩写 7 个写路径方法（`file_presign_urls` 并入）+ service 编排抽 4 个 `*_with_store` 泛型入口 + **HTTP 测试经注入的内存 store 运行**（用户裁决：HTTP 层不模拟到真落库，store 单独由 contract 验证）

## 1. 交付物

| 类别 | 文件 | 说明 |
|---|---|---|
| trait 扩写 | `src/store/mod.rs` | `save_file_info` / `delete_file_info(id, scope)` / `delete_file_metadata_by_id`（裸 id，cleanup 跨租户路径，注释标明）/ `save_presign_url` / `delete_presign_urls_for_file` / `delete_expired_presign_urls` / `find_expired_temporary_files` |
| SQL 实现 | `src/store/sql.rs` | 7 方法 SQL **逐字迁自** `services/file.rs` |
| InMemory | `src/store/in_memory.rs` | presign 行容器 + 写路径镜像；**改为默认编译**（见 §5） |
| Service 编排 | `src/services/file.rs` | `upload_with_store` / `delete_file_with_store` / `create_presign_url_with_store` / `cleanup_expired_with_store`；`FileService::with_store` 注入装配，`new` 委托 |
| 路由装配 | `src/routes/mod.rs` | `create_state_with_store`（注入）；`create_state` 仍是唯一生产装配点 |
| Contract | `tests/file_metadata_store_contract_test.rs` | 读路径 + 写路径契约（两臂） |
| InMemory 业务测试 | `tests/file_write_store_inmemory_test.rs` 等 | 零 DB |
| **HTTP 测试改造** | `upload_hash_test` / `tenant_isolation_test` / `query_files_test` | 22 例：21 例经注入的内存 store，1 例保留真库冒烟（见 §2） |
| Fixture | `tests/common/mod.rs` | 新增 `inert_pool()`（绊线池）与 `local_storage()` |

## 2. HTTP 用例逐条映射（替代首版"全部保留"的裁决）

| 旧 target | 用例 | 现在怎么跑 | 裸 SQL 断言的去向 |
|---|---:|---|---|
| `query_files_test` | 12 | **内存 store**（零 DB） | seed 由裸 INSERT 改为 `store.insert`（列值一致）；无落库断言 |
| `tenant_isolation_test` | 5 | **内存 store** | `COUNT(*)` → `store.len()`；`COUNT(*) WHERE id` → `get_file_info(CrossTenant)` 存在性 |
| `upload_hash_test` | 4 | **内存 store** | `hash` 列读取改为 `store.get_file_info(..).hash` |
| `upload_hash_test` | 1（`upload_persists_sha256_of_known_content`） | **保留真库** | 原样（裸 SQL 读 hash 列） |

- 断言语义不变，只换了观测方式：HTTP 测试断言"service 把正确的值交给了 store"；"store 把值真正写进 MySQL 列"由 contract 承担（写路径步骤 1 的 save→get 往返含 `hash`）。
- 保留 1 例真库的原因：注入绕过了生产装配（`create_state` → `SqlFileMetadataStore`）。这一例是唯一覆盖"默认装配 + 真列写入"的用例，成本 1 个库。
- 原先写在用例注释里的 SQL 语义（如 "this exercises the real DB path" 的巨大 OFFSET）由 contract MySQL 臂步骤 5（`u32::MAX` offset）接住，未丢失。

## 3. 突变验证（证明内存模式下断言仍有效、且确实经由注入的 store）

| 故意弄坏 | 期望变红 | 实测 |
|---|---|---|
| service 不再写 hash（`hash: None`） | upload_hash_test | **5/5 红**（含 4 个内存用例） |
| service 丢掉 `user_id` 过滤 | query_files_test | 3/12 红 |
| 内存 store 查询忽略租户 scope | query_files_test | **10/12 红** |
| 内存 store 读取忽略租户 scope | tenant_isolation_test | 2/5 红（`tenant_a_cannot_delete_tenant_b_file` 等） |

四处突变均被抓住，还原后 md5 一致。第 3、4 行同时证明 HTTP 请求确实走到了注入的 store，而不是绕过它。

## 4. 复测（同口径：默认臂逐 target，harness 时间；pass2 热跑，共享实例已清理）

| target | 用例 | 建库/遍 | 真库 pass2 | 切换后 pass2 |
|---|---:|---:|---:|---:|
| `query_files_test` | 12 | 12 → **0** | 8.23 s | **0.23 s** |
| `tenant_isolation_test` | 5 | 5 → **0** | 2.42 s | **0.14 s** |
| `upload_hash_test` | 5 | 5 → **1** | 3.15 s | **1.21 s** |
| 三 target 小计 | 22 | 22 → **1** | **13.80 s** | **1.58 s** |
| `file_metadata_store_contract_test` | 6 | 2 | 2.03 s | 2.29 s |
| inmemory 两 target | 17 | 0 | — | 0.01 s |

- file-service 默认臂每遍：三个 HTTP target 省 **~12.2 s**、建库少 **21 次**。
- 默认臂全量 64 例 0 失败（首版为 44 例）。

## 5. 对既有约定的两处修改（需评审知悉）

1. **内存实现进默认编译**。`store::in_memory` 去掉 `#[cfg(any(test, feature = "test-kit"))]`，三个 test target 去掉 `required-features`。
   - 原因：workflows 中没有任何 `--features test-kit`，**CI 此前一次都没跑过 contract / inmemory 测试**（WP-1C-01/02 起即如此）；HTTP 测试要注入内存 store 也必须在默认 build 可用。
   - 影响：无生产代码路径引用。回退方式：恢复 1 行 cfg，并给 CI 全线加 feature。
2. **HTTP 组合用例不再默认保留**（任务书 §2 纪律），按用户裁决改为分层。

## 6. 方言非等价项（HTTP 层不依赖这些行为）

| 项 | 处置 |
|---|---|
| MySQL `*_ai_ci` LIKE 大小写不敏感 vs 内存敏感 | HTTP 测试只用小写文件名；大小写语义由 contract 既有豁免条款约束 |
| `file_presign_urls.file_id` 真实外键 | 内存无 FK；FK 行为只在 contract SQL 臂成立 |
| 内存 save「存在即替换」vs SQL 裸 INSERT 重复 PK 报错 | 上传 id 为服务端 UUID，不可撞 |

## 7. 门禁（全过）

`cargo fmt --check`；`cargo clippy -p file_service --all-targets -- -D warnings`（默认 features，CI 口径）；`check --features postgres --tests`；`check-service-standard` / `check-spec` / `contracts-gen --check` / `check-db-naming` / `check-tenant-scope` / openapi 无漂移。

## 8. 遗留风险

1. token / notification / prue / audit 的内存实现仍挂在 `test-kit` 后，CI 同样不跑——待各自分支按 §5.1 同样处理。
2. 其余服务的 store 目前是 service 内联 `SqlXxx::new(pool)`，**没有可注入字段**，HTTP 层尚无法切内存 store。
3. `login`/`presign` 的 S3 后端行为与"补偿删对象失败仅记日志"分支仍只有真库/集成覆盖，保持原状。
