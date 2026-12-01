# WP-1C 全仓 Store 切片前期调查（P0）

**状态：SURVEY COMPLETE DRAFT（P0 只读调查，零代码改动）——切片顺序待用户确认后进 P1**
**调查日期：** 2026-12-02
**被测基线：** research/wp1c-03-stage-a-oauth-client-assessment HEAD（= github/main `bd5722f8` + 3 docs 提交；与 WP-0 基线 `8381301b` 的代码差异仅 token/file 两服务 Store 抽取）

## 文档索引

| 文档 | 内容 | 对应任务书子项 |
|---|---|---|
| [01-test-inventory.md](01-test-inventory.md) | 测试资产全量盘点：target 枚举、静态计数、L1-L4 分类、token/file 重测 | P0-1 |
| [02-table-aggregates.md](02-table-aggregates.md) | 38 张业务表清单 + 25 个候选 Store 聚合边界 + 孤儿表发现 | P0-2 |
| [03-dialect-risks.md](03-dialect-risks.md) | SQL 方言特性风险扫描（A/B/C 三档判定）+ 分歧点清单（含 4 项新发现） | P0-3 |
| [04-transaction-whitelist.md](04-transaction-whitelist.md) | 全部事务/行锁/迁移恢复定位 + 「必须保留真库」白名单 + 迁移候选清单 | P0-4 |
| [05-store-template.md](05-store-template.md) | WP-1C-01/02 范式核对 → 标准模板清单 + 复制 checklist | P0-5 |
| [06-db-cost-audit.md](06-db-cost-audit.md) | 建库成本审计：~360 次/遍建库、残留 1409+155 库实测、目标态对比 | P0-6 |
| [07-slice-roadmap.md](07-slice-roadmap.md) | **切片总清单与路线图（最终交付物，待确认）** | P0-7 |
| artifacts-ref/ | WP-0 R1 基线数据副本（execution-baseline-ALL.csv / layer-aggregate.json / machine-env.json）+ 本次建库调用矩阵 | 证据 |

## 核心结论速览

1. **切片建议**：S1 OAuthClientStore（评估毕，第一刀）→ S2 File 写路径收口（src 无事务最大安全收益区）→ S3 notification 读视图 → S4 prue 三方言试点 → S5 audit / S6 IAM 只读（需补评估）→ H1-H5 暂缓（白名单区）。
2. **白名单硬约束**：token grant/bootstrap 全族、notification publish/projection、iam 全部事务域永不迁 InMemory（04 §5）。
3. **测试提速的隐藏大头**：逐用例建库+全迁移且无清理（每遍 ~360 次建库）；共享实例残留 MySQL 1409 / PG 155 库。
4. **范式已定型**：contract 2 臂（InMemory+MySQL）+ PG 独立专用文件（`#![cfg(feature="postgres")]` + TEST_PG_URL）；`test-kit = []` 空 feature + required-features（05）。
