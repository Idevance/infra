# WP-LMMS-TEST-ARCHITECTURE-WP0 — 执行进度记录

- 日期：2026-12-01
- 基线：`main @ 17b8924e4d848a7bb7cbdbac32e36c766160fbd3`
- 工作分支：`work/wp-lmms-test-architecture-wp0`
- 状态：**inventory automation 已实现；真实 Cargo discovery 尚待 CI 执行；全仓性能基线尚未完成。**

## 已完成

1. 增加 `scripts/test-inventory.js`：
   - 通过 `cargo metadata --no-deps` 枚举 workspace package 与 test targets；
   - 通过 `cargo test --workspace -- --list` 获取 Rust 测试名称，不执行测试 body；
   - 连续执行三次并记录首次构建/发现与两次暖缓存发现耗时；
   - 清除可能导致误连真实基础设施的 MySQL、PostgreSQL、Redis 环境变量；
   - 记录 JS/TS、Java、E2E 测试源文件清单，但明确只报告文件数，不冒充用例数；
   - 输出 JSON 与 Markdown artifact。
2. 增加 `.github/workflows/test-inventory.yml`：
   - 支持手动触发；
   - 在相关文件进入 main 后自动执行；
   - 使用独立 concurrency group，保留最新 inventory run；
   - 上传 30 天的 inventory artifact。
3. 对脚本进行了静态 JavaScript 语法检查，结果通过。

## 当前静态仓库盘点（文件数量，不是用例数量）

| 项目 | 数量 | 口径 |
|---|---:|---|
| Cargo.toml | 33 | 含 workspace 根 manifest |
| Rust `libs/*/tests` 与 `services/*/tests` 源文件 | 137 | 含 common fixture 模块文件 |
| JS/TS test/spec 源文件 | 23 | 文件数 |
| Java `src/test/java` 源文件 | 11 | 文件数 |
| E2E 源文件 | 8 | 文件数 |

这些数字来自当前仓库 Git tree 静态扫描；它们不是测试用例数，也不是 L1-L5 分类结果。

## 尚未完成 / 阻塞项

1. 当前执行环境没有 LMMS 仓库 checkout，也没有可用的本地 Cargo build workspace，因此不能诚实声称已在本地执行 `cargo test -- --list`。
2. inventory workflow 文件只有合并进 main 后，才会由 main push path filter 自动触发；当前 GitHub 工具连接没有 workflow_dispatch 写操作。
3. Cargo 三次 discovery 时间仅衡量构建/枚举，不等于测试执行耗时。完整性能基线还需分别采集 L1/L2、SQLite、MySQL、PostgreSQL、Redis/Rabbit、L4 和 E2E 的运行时间及 fixture/migration 计数。
4. 137 个 Rust integration-test 源文件需要逐 target 复核依赖能力并落入 L1-L5；不能仅凭文件名分类。当前既有 `test:logic` 白名单仅可作为初始候选，不可直接视为最终分层。

## 下一步

- 先通过 PR CI 验证 inventory script 与现有仓库门禁兼容；
- 合并后运行 WP-0 inventory workflow，保存真实 Cargo test discovery 结果；
- 根据 inventory 逐个审查 test target，建立 fail-closed 分类 manifest；
- 再按固定 runner、固定 commit、暖缓存重复测量各层真实测试耗时。未完成这些步骤前，不宣称 WP-0 完成。
