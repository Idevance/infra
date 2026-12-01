# WP-0-R1 — Independent Review Corrections

**基线**：`10800bcc9f0f69873ce811df8773369c6e86e2b9`  
**分支**：`review/wp0-inventory-corrections-r1`  
**范围**：只校准 WP-0 统计与 WP-1 计划，不改生产代码、不改测试实现、不执行/跳过测试、不启动 WP-1。

## 1. 已完成的文档校准

| 项 | 校准 |
|---|---|
| L1 targets / cases | 以 `layer-aggregate.json` 为准：95 targets / 573 passed + 2 ignored；分类章节原写 88 / 532，已修正 |
| L4 duration | 以原始聚合 543.343s 为准；分类文档原写 560.7s，已修正 |
| L4 share | 543.343 / 1278.638 = 42.5%；性能解读已修正 |
| Mock candidates | WP-1 两批清单按文件用例数合计 37 + 51 = 88；优化分析原写 114，缺少 26 个测试函数级映射。已将 88 标为当前已映射候选，114 不再作为确认事实 |
| InMemory visibility | 禁止仅使用库 crate 的 `#[cfg(test)]` 供独立 integration tests 导入；改为 test-support crate 或显式 test-kit feature |
| MySQL reuse | 取消默认共享库+TRUNCATE 的推进假设；未完成隔离/恢复证明前禁用、不计收益 |
| Ignored / Java / JS | 明确区分 inventory parser、执行基线、声明用例和本轮实际执行量 |

## 2. 权威统计口径

### Rust 默认臂

来源：`docs/testing/artifacts/layer-aggregate.json`，各层毫秒值相加：

- L1：95 targets，452.314s，573 passed，2 ignored
- L2：9 targets，22.117s，42 passed
- L3：34 targets，260.864s，111 passed，4 failed，1 ignored
- L4：56 targets，543.343s，370 passed，10 failed
- 合计：194 targets，1278.638s（报告四舍五入为 1278.6s），1096 passed，14 failed，3 ignored

L1-L4 的 pass1 墙钟合计与总墙钟一致；PG 臂另计，不叠加进默认臂总数。

### 非 Rust

- JS/TS：23 个测试源文件；227 个本轮可执行用例；另有 7 个因 fixture 缺失不可执行。
- Java：sdk/java 本轮执行 30；examples/java8-webapi 另有 5 个声明用例但本轮未执行；静态声明总量 35。
- E2E：约 245 为 YAML 静态估算，未执行，不计入本轮通过数。

### Ignored 口径

Inventory parser 的 `ignored_test_count=0` 只是当前 `--list` 解析产物，不能代表执行时没有 ignored。执行基线明确记录 3 ignored（2 个显式 `#[ignore]` + 1 个需外部库的测试）。后续应由发现脚本解析 libtest 的 ignored 标记或单独采集执行摘要，避免继续混用。

## 3. Mock 候选数量的裁决

WP-0 优化分析表格当前可见条目：
- token revoke / refresh_marker / auth_code：12
- token oauth_client：13
- token service_jwt_grant 非原子性部分：约 12
- iam permission_create / tenant_register：6
- notification 五组：32
- iam internal_users / internal_membership seed 子集：13

合计 88。原“约 114”比可追溯清单多 26，尚未提供文件名、测试函数名、当前层级、拟替换依赖、保留的 DB 断言和预计耗时。故 26 例不能推定存在，也不能用于验收。后续若要恢复 114，必须新增逐测试函数映射，并解释与现有 88 的去重关系。

## 4. WP-1 架构硬约束

1. Store trait 抽取不得改变 SQL、事务边界、错误语义和调用顺序；先完成 DB 实现等价性验证，再接入 InMemory。
2. 独立 integration test 编译依赖库时，依赖库本身通常不启用 `cfg(test)`。InMemory 测试支持必须通过独立 test-support crate，或显式、仅测试使用的 feature 暴露；不得把生产默认 feature 打开。
3. InMemory 不是 SQL 正确性替代品。原有 DB 测试和断言保留、继续执行；L2 新测试补充业务语义，不得用其替换迁移、唯一约束、并发、事务、方言、租户隔离等 DB 验证。
4. MySQL 跨用例共享可变 schema 默认禁止。若另提方案，必须逐 target 证明并发隔离、唯一约束、外键、触发器、事务、全局状态、清理失败与进程崩溃恢复；独立实验至少 20 次串行和 20 次并行重复，含故障注入。未通过不得进入默认测试路径。
5. PG TEMPLATE 可单独验证，但模板必须来自完整成功迁移的专用模板库；验证扩展、角色/权限、连接池、并发建库、失败清理和 CI 服务版本一致性。不得改变生产迁移路径。
6. 所有新增 L2 用例必须有逐函数映射：原测试函数、原断言、依赖的 Store 方法、InMemory 状态模型、错误映射、TTL/时钟语义、保留的 DB 覆盖点。
7. 先以 token-service 做小纵切：revoke / refresh_marker / auth_code；不同时推进 IAM、notification、共享数据库和 CI 大矩阵。样板通过后再横切。

## 5. 性能验收修订

- 默认臂 1278.6s、PG 臂 382.9s 是 WP-0 实测基线。
- 750s / 250s 仍是方向性目标，不是当前已证实可达的承诺。
- 每阶段以同机器、同 commit 基线、同 features、同串行/线程参数复测；同时报告 pass1/pass2、逐 target 时长、测试数和失败/ignored。
- 性能收益必须按被移出默认路径的真实 DB 初始化成本计算；仅新增更快的 L2 测试、但原 L3/L4 仍全量执行，不得宣称减少默认臂墙钟。
- 不允许删除、忽略、降频或弱化原测试断言来达到目标。若 CI 分层，只能改变 job 分组，不得减少合并门禁所覆盖的测试集合。

## 6. 本分支完成状态

已修正统计与方案文档；尚未补造缺失的 26 个 Mock 候选，因为没有证据支持具体测试函数。WP-1 尚未启动。下一步应由独立复审确认本修订，然后单独批准 token-service 样板纵切。
