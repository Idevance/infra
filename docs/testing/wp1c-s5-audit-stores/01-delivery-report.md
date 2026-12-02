# WP-1C-S5 audit 双小 Store 交付报告

**日期：** 2026-12-02
**分支：** `feat/wp1c-s5-audit-stores`（自 github/main `bd5722f8`）
**Spec：** `docs/superpowers/specs/2026-12-02-wp1c-s5-audit-stores-design.md`
**范围：** `AuditEventStore`（persist 幂等 upsert）+ `OperationLogStore`（读 list/get/count/query + 保留期 COUNT 分档）；DELETE 清理路径不迁

## 1. 交付物

| 类别 | 文件 | 说明 |
|---|---|---|
| Store 契约 | `src/store/mod.rs`（新） | 两 trait + `AuditStoreError` + `From→AppError`（Backend 脱敏）+ `RetentionCounts` |
| SQL 实现 | `src/store/sql.rs`（新） | `SqlAuditEventStore`（双方言 upsert `?::json` 逐字）+ `SqlOperationLogStore`（读路径/分档 COUNT 逐字） |
| InMemory | `src/store/in_memory.rs`（新） | `InMemoryAuditEventStore`（upsert 幂等只刷 received_at）+ `InMemoryOperationLogStore`（过滤/分页/分档镜像）+ `set_forced_error` |
| Service 委托 | `consumer.rs` / `services/audit.rs` / `services/cleanup.rs` | `persist` 签名与 `HandlerError::Transient` 映射、warn/info 日志原样；读方法签名零改动（`parse_time_bound` 留 service） |
| Contract 测试 | `tests/audit_store_contract_test.rs`（test-kit） | 两臂共享断言：upsert 幂等（SQL 臂真库 COUNT 验证）、OperationLog 过滤/分页/分档 |
| InMemory 测试 | `tests/audit_store_inmemory_test.rs`（test-kit） | 4 例零 DB：upsert 幂等/forced-error/查询过滤与时间界/分档边界 |
| Fixture | `tests/common/mod.rs`（新） | 共享 MySQL 唯一库 + audit `ensure_schema` |
| Cargo.toml | test-kit feature + async-trait/uuid 依赖 + 2 `[[test]]` | 模板范式 |

## 2. 用例映射表

| 旧用例 | 裁决 | 新位置 |
|---|---|---|
| `pg_roundtrip_test` persist 幂等(:99)/列形状(:148) | **保留真库**（任务书指定：PG `ON CONFLICT` + `?::json` + 列形状方言保真） | — |
| `login_risk_test`(2 例，Redis) | 保留（Redis 组合，与本切片无关；注：本机 testcontainers 不可用为**预先存在的环境限制**，干净基线 `bd5722f8` 同样失败） | — |
| `models_test` | 保留（纯模型，零 DB） | — |
| `get_stats` 的 DELETE 清理路径 | **不迁**（`cleanup_sql` 字符串拼时间字面量 C 级——PG 会话时区敏感、绕过 bind） | 真库保留 |
| 新增 | contract 2 例 + inmemory 4 例 | 本切片 |

## 3. 复测（同口径 pass2，测试体 harness 时间）

| target | 建库/遍 | 切片后 pass2 |
|---|---:|---:|
| `audit_store_inmemory_test`（新增，4 例） | **0** | 0.00s |
| `audit_store_contract_test`（新增，2 例） | **1**（1 库 1 迁移，audit 仅 V001 18 行 SQL） | 1.83s |
| 既有 pg_roundtrip/models/login_risk | 零改动 | — |

audit 测试资产少（survey P2 定位「收益小，可顺手」），本切片价值 = Store 结构收口 + 为未来 audit 域业务测试提供零 DB 承载层。

## 4. 门禁（全过）

fmt / clippy `-D warnings`（test-kit）/ 默认臂全量（除预先存在失败的 `login_risk_test`，基线同样失败）/ `check --features postgres --tests` / service-standard / spec / contracts / db-naming / openapi 无漂移。

## 5. 遗留风险

1. `login_risk_test` 本机失败为环境固有（testcontainers 不可用），CI 有 Redis service 应为绿；未改动。
2. `cleanup_sql` 的 C 级缺陷（字面量拼接）**未顺手修正**（红线：不顺手修生产行为）；如需修复应单独立项（改为 bind 参数）。

## 6. 补充（同日）：内存实现进默认编译

CI 不带 `--features test-kit`（workflows 中无任何引用），本切片新增的 contract / inmemory 测试此前在 CI 上**一次都没跑过**。`store::in_memory` 去掉 `cfg(any(test, feature = "test-kit"))`，两个 test target 去掉 `required-features`。无生产代码路径引用。回退 = 恢复 1 行 cfg + CI 全线加 feature。与 S1/S2/S4 同一处理。
