# WP-1C-S3 notification 读视图 Store 交付报告

**日期：** 2026-12-02
**分支：** `feat/wp1c-s3-notification-readview`（自 github/main `bd5722f8`）
**Spec：** `docs/superpowers/specs/2026-12-02-wp1c-s3-notification-readview-store-design.md`
**范围：** `db.rs:443-633` 读视图四方法抽 `AnnouncementReadStore`（SQL + InMemory）；publish/projection/welcome 白名单零触碰

## 1. 交付物

| 类别 | 文件 | 说明 |
|---|---|---|
| Store 契约 | `src/store/mod.rs`（新） | trait（list_for_user/mark_all_read/mark_delivered_read/unread_count）+ `AnnouncementReadStoreError` + `From→AppError`（Backend 脱敏）+ `ReadOutcome`（自 db.rs 移入、db.rs re-export 保路径）+ `Clock`/`SystemClock` |
| SQL 实现 | `src/store/sql.rs`（新） | `SqlAnnouncementReadStore`；MySQL/PG QueryBuilder 双臂 + `push_user_filters` + `DELIVERED_ACCESSIBLE` + `SELECT_COLS`/`FROM_JOINS` **逐字迁入**；`INSERT IGNORE`/`ON CONFLICT DO NOTHING` upsert 逐字；DB 端 `NOW()` 谓词保持字面量（不改写为 bind） |
| InMemory | `src/store/in_memory.rs`（新） | announcements/deliveries/reads 三容器 + `ManualClock`（token 模板）+ `set_forced_error` + 种子 API（`seed_announcement`/`seed_delivery`）；「先写后判」三态单锁等价；upsert affected（首次 1/重复 0）镜像 |
| Service 委托 | `src/db.rs` | 四方法签名不变（`AppResult`），`SqlAnnouncementReadStore` 委托 + `From<StoreError> for AppError`；bin crate（main.rs）加 `mod store` |
| Contract 测试 | `tests/announcement_read_store_contract_test.rs`（test-kit） | 两臂共享数据集与断言：过滤/排序 tie-break/分页/read 回填/跨租户/三态/mark_all_read/unread_count |
| InMemory 测试 | `tests/announcement_read_store_inmemory_test.rs`（test-kit） | 6 例零 DB 零 sleep：ManualClock 推进 expire 边界（严格不等式 `expire_at == now` 即过期）、排序、upsert affected、三态、跨租户、forced-error |
| Cargo.toml | test-kit feature + 2 `[[test]]` | 模板范式 |

## 2. 用例映射表

| 旧用例 | 裁决 | 说明 |
|---|---|---|
| `rest_handler_test`（16 例：read_one_*/unread_count_*/list 等） | **保留真库** | HTTP+JWT 鉴权+FakeRedis+DB 组合，不等价于 Store 层；已读/未读 HTTP 断言依赖路由层 |
| `announcement_tenant_security_test` | 保留 | 同上（租户安全 HTTP 组合） |
| `membership_projection_test` / `welcome_consumer_test` / `announcement_publish_test` / `announcement_recipient_test` | **保留（白名单）** | publish tx2/FOR UPDATE/JSON 删除语义分歧/welcome 五表事务——survey 04 §5，零触碰 |
| `pg_roundtrip_test` | 保留 | PG `ON CONFLICT`/`$3::jsonb` 真库保真 |
| 新增 | contract 2 例 + inmemory 6 例 | 本切片 |

## 3. 方言非等价项（contract 处置 + 文档化）

| 项 | 处置 |
|---|---|
| SQL 端 `NOW()` 数据库时钟 vs InMemory 注入 Clock | contract 用 `Utc::now()±` 相对时间对齐两臂（MySQL 会话时区已锁 UTC）；边界精度测试只在 InMemory（ManualClock） |
| upsert affected 语义 | MySQL `INSERT IGNORE` 与 PG `ON CONFLICT DO NOTHING` 一致（首次 1/重复 0）——一致项，两臂断言 |
| MySQL JSON 删除语义分歧（survey 03 §3） | 在 projection 域（白名单），本切片不涉及 |

## 4. 复测（同口径 pass2，测试体 harness 时间；清理后干净环境实测）

| target | 建库/遍 | 切片后 pass2 |
|---|---:|---:|
| `announcement_read_store_inmemory_test`（新增，6 例） | **0** | 0.00s |
| `announcement_read_store_contract_test`（新增，2 例） | **1**（1 库 1 迁移） | 2.03s |
| 默认臂全量 16 targets | 既有规模不变 | 全绿 |

如实说明：rest_handler 16 例保留（HTTP 组合），故默认臂建库次数不变；本切片价值 = 读视图语义的 Store 收口 + 零 DB 承载层（后续业务测试可经 `*_with_store`/store trait 零库驱动）+ 白名单安全绕行。

## 5. 门禁（全过）

fmt / clippy `-D warnings`（test-kit）/ 默认臂全量 16 targets 绿 / `check --features postgres --tests` / service-standard / spec / contracts / db-naming / openapi 无漂移。

## 6. 遗留风险

1. SQL 端 `NOW()` 为数据库时钟、InMemory 为应用时钟——两臂在时钟偏移极端场景（应用与 DB 跨机）语义有微小差异；单机共享实例部署下无实际影响（文档化于 spec §2）。
2. `list_for_user` 的 `offset = ((page-1)*size)` u32 乘法溢出行为保持原实现（逐字迁移，未顺手修正）。
