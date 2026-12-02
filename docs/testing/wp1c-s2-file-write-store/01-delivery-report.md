# WP-1C-S2 file-service 写路径 Store 收口交付报告

**日期：** 2026-12-02
**分支：** `feat/wp1c-s2-file-write-store`（自 github/main `bd5722f8`）
**Spec：** `docs/superpowers/specs/2026-12-02-wp1c-s2-file-write-store-design.md`
**范围：** `FileMetadataStore` 扩写 7 个写路径方法（`file_presign_urls` 并入）+ service 编排抽 4 个 `*_with_store` 泛型入口；HTTP 组合测试收口裁决

## 1. 交付物

| 类别 | 文件 | 说明 |
|---|---|---|
| trait 扩写 | `src/store/mod.rs` | `save_file_info` / `delete_file_info(id, scope)` / `delete_file_metadata_by_id`（裸 id，cleanup 跨租户路径，注释标明）/ `save_presign_url` / `delete_presign_urls_for_file` / `delete_expired_presign_urls` / `find_expired_temporary_files` |
| SQL 实现 | `src/store/sql.rs` | 7 方法 SQL **逐字迁自** `services/file.rs`（INSERT 12 列 / QueryBuilder where_id+and_tenant / presign INSERT 7 列 / cleanup 谓词与 LIMIT） |
| InMemory | `src/store/in_memory.rs` | 新增 `presigns: Vec<PresignUrl>`；save 沿用 WP-1C-02「存在即替换」裁决；过期过滤 `expires_at <= now`；排序/limit 镜像 |
| Service 编排 | `src/services/file.rs` | `upload_with_store` / `delete_file_with_store` / `create_presign_url_with_store` / `cleanup_expired_with_store` 模块级泛型入口（大小限制/scope 裁决/TTL/SHA-256/补偿删对象/幂等重试语义全部承载）；`FileService` 方法薄委托；私有 SQL 方法删除；`pool_ref()` 保留 |
| Contract 扩写 | `tests/file_metadata_store_contract_test.rs` | 写路径契约套件（save→get 全列往返/scope 隔离删除/裸 id 删除/presign 生命周期/过期 presign 清理边界/cleanup 枚举谓词与 limit） |
| InMemory 新测试 | `tests/file_write_store_inmemory_test.rs`（test-kit） | 7 例零 DB 零 HTTP：SHA-256 持久化/empty+同内容同 hash/oversize 拒绝无记录/cross-tenant 拒绝/delete 终态幂等/cleanup 过期过滤（手工构造过期行，零 sleep）/presign TTL 校验 |
| Fixture | `tests/common/mod.rs` | 新增 `local_storage()` helper（tempdir LocalStorage，不连 DB） |

## 2. 用例逐条映射表（收口裁决：如实记录）

| 旧 target（用例） | 裁决 | 理由 |
|---|---|---|
| `upload_hash_test`（5） | **保留** | HTTP multipart + JWT 鉴权 + LocalStorage + DB 四层组合：multipart 解析、路由层行为、`oversize 413` 与 `DB 持久化 hash` 的组合断言只有真 HTTP 才等价。其中「hash 列持久化」语义已由 inmemory 新测试以业务入口等价承载（`upload_persists_sha256_of_content`），但旧用例不删（组合行为仍是唯一覆盖） |
| `tenant_isolation_test`（5） | **保留** | JWT tid claim→scope→跨租户拒绝/401/删除隔离，鉴权组合不等价 |
| `query_files_test`（7） | **保留** | normalize+scope+鉴权组合；store 查询语义已由 WP-1C-02 contract/inmemory 承载，HTTP 层保留 |
| `pg_correctness_test`（3） | 保留 | 任务书指定 PG 版保留 |
| 新增 | contract 写路径 2 例 + inmemory 7 例 | 本切片 |

**结论：S2 预期「大多保留」成立——五个组合 target 全部保留，零删除。**

## 3. 方言非等价项（contract 处置）

| 项 | 处置 |
|---|---|
| **`file_presign_urls.file_id` 真实外键**（FK → file_files.id） | contract presign 场景先建父行再插 presign（SQL 臂尊重 FK）；InMemory 无 FK——非等价项文档化，SQL 臂为真值 |
| InMemory save「存在即替换」vs SQL 裸 INSERT 重复 PK 报错 | WP-1C-02 既有裁决沿用；上传 id 为服务端 UUID 实际不可撞（头注释 + 报告记录） |
| presign 生成依赖存储后端（LocalStorage 无原生 presign → `FILE_PRESIGN_3003`） | inmemory 测试覆盖 fail-closed 错误路径；S3 presign URL 生成正确性只能 S3 后端真库/集成覆盖（既有行为） |

## 4. 复测（同口径 pass2，测试体 harness 时间；清理后干净环境实测）

| target | 用例 | 建库/遍 | 基线 pass2（调查 01 §4.1） | 切片后 pass2 |
|---|---:|---:|---:|---:|
| `file_write_store_inmemory_test`（新增） | 7 | **0** | — | **0.01 s** |
| `file_metadata_store_contract_test`（扩写） | 4→6 | 1 | 3,342 ms | 2,030 ms |
| `upload_hash_test` | 5 | 5（保留） | 4,671 ms（WP-0 3,187） | 3,150 ms |
| `tenant_isolation_test` | 5 | 5（保留） | 4,113 ms（WP-0 3,125） | 2,420 ms |
| `query_files_test` | 12 | 6（保留） | 9,623 ms（WP-0 6,621） | 8,230 ms |

- 建库次数：默认臂不变（组合用例保留），新增 inmemory 零库承载。
- 旧组合 target 的 pass2 在干净环境全部回落到 WP-0 基线附近（此前调查期的 4,671/4,113/9,623 含当时机器负载）。
- 默认臂全量绿（lib 6 + 各 target）。

## 5. 门禁（全过）

fmt / clippy `-D warnings`（test-kit）/ `check --features postgres --tests` / service-standard / spec / contracts / db-naming / openapi 无漂移。

## 6. 遗留风险

1. `upload_with_store` 的补偿路径（对象写成功→元数据失败→补偿删对象）由 InMemory forced-error 可测，但「补偿删对象失败仅记日志」分支（双重失败）仍只有真库/日志观察——保持原行为未加断言。
2. InMemory 无 FK 约束：`save_presign_url` 引用不存在的 file_id 在 InMemory 静默成功（SQL 臂报 1452）——契约文档化，SQL 臂为真值。
