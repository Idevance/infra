> **FIX5 supersedes the original digest-format and token-length assumptions below:** stored values now use `sha256:<64 hex>`; seed tokens accept 6..=256 characters, including 64-hex plaintext. See `WP-LMMS-CONSUMER-BOOTSTRAP-FIX5-DELIVERY.md`.

# WP-LMMS-CONSUMER-BOOTSTRAP-FIX2 交付报告

> 状态：**READY FOR INDEPENDENT REVIEW**（Draft PR，未合并）
> 分支：`fix/consumer-bootstrap-fix2`（基于 PR #38 HEAD `1725c4aa`）
> 仓库：https://github.com/luqizheng/lmms
> 本报告不含任何真实凭证；测试与示例中的 token 全部为占位值。

## 1. 执行前基线与分支

- PR #38 HEAD 确认为 `1725c4aa27804ca500b169e4d7d6e6d002a2be48`（与任务书基线一致，无新提交）。
- 本地 `main`（`1eb1a088`）落后 `github/main`（`54ef3420`，PR #37 合并），与本任务无关（按任务书从 PR #38 HEAD 建分支）。
- 全程在独立 worktree `C:/projects/lmms-consumer-bootstrap-fix2` 执行，未触碰 PR #38 的 worktree（`lmms-consumer-bootstrap`）与分支。
- 执行前工作区 clean。

## 2. 修复文件清单

| 文件 | 变更 |
| --- | --- |
| `services/token-service/src/models/bootstrap_token.rs` | P1-01（占位值/重复 token/格式校验）+ P2-01（独占创建） |
| `services/token-service/src/db.rs` | P1-02（V008 行锁事务重写） |
| `services/token-service/tests/bootstrap_v008_concurrency_test.rs` | 新增：MySQL 并发测试 6 例 |
| `services/token-service/tests/bootstrap_v008_concurrency_pg_test.rs` | 新增：PG 并发测试 6 例 |
| `services/token-service/tests/bootstrap_seed_config_test.rs` | 生成文件 0600 断言（unix） |
| `examples/docker-deploy/{start.sh,start.ps1}` | P2-02 + seed 内容 fail-fast 预检 |
| `examples/docker-deploy-full/{start.sh,start.ps1}` | 同上 |
| `examples/docker-deploy{,-full}/config/token-service/README.md` | 新增：模板使用与硬性要求说明 |
| `examples/tests/test-start-prechecks.sh` | 新增：脚本预检黑盒测试（34 例） |
| `docs/superpowers/specs/2026-12-01-consumer-bootstrap-fix2-design.md` | 新增：设计 spec |

## 3. P1-01：seed 解析 fail-closed 强化（修复前后）

**修复前**：`parse_seed_file` 仅拒绝非法 JSON / 空 services / 重复 owner / 非法 owner 字符 / 空 token。同一 token 配给多个 owner、`CHANGE_ME_*` 占位值、64 位纯 hex 明文均被静默接受。

**修复后**（全部 fail-closed，拒绝启动）：

1. **重复 token 值**：按实际 token 值判重（HashMap token→首个 owner）；错误信息点名双方 owner 与错误类型，绝不回显 token 值/摘要。实现过程中单测曾抓到一个真实泄漏 bug（get 返回的是 token 值本身被当 owner 打印），已修复并有回归断言。
2. **占位值**：`is_placeholder_token()` 集中化（`change_me` 前缀大小写不敏感 + 精确 `__set_by_ops__`）；与示例 `.example` 文件、`.env.example` 的实际占位约定一致。**dev 合法 token（`dev-bt-*`）明确不被误判**（有专项断言）。
3. **格式**：禁止空白/控制字符、>256 字符、64 位纯 hex（后者与存储摘要格式冲突、存入即永久无法认证——原来只在文档里"建议不要"，现在程序拒绝）。

**保护链完整性**（审查重点 1）：生产入口唯一——`main.rs → seed_bootstrap_tokens(_with) → resolve_seed_source → parse_seed_file → seed_pairs`，全程过校验；`seed_pairs` 是纯写入器，直接调用仅限测试（已在其文档注释声明）。部署入口 fail-fast：start.sh/start.ps1 在 docker up 前用**同一占位清单**拦截 + 按 token 值检测重复（见 P2-02）。权威校验只在 Rust 一处维护，脚本不重复安全规则。**未加 DB 唯一约束**：解析层 fail-closed 已拦截，加 schema 约束属于为已拦截风险叠加防护（工程原则：不为理论风险增加复杂度；且涉及新增迁移）。

## 4. P1-02：V008 ⊗ rotate 并发安全方案（事务/锁策略）

**修复前**（FIX1 实现）：无锁读全表 → 内存逐行 SHA-256 → 逐行 autocommit `UPDATE ... WHERE owner = ?`。rotate 在读与写之间提交 → 迁移用旧值摘要覆盖新 token（丢失更新），`#old` 行也可能遗漏。

**修复后**：`v008_digest_bootstrap_tokens` = 有界重扫（≤3 轮）驱动 `v008_convert_owners_locked`：

- **每轮一个事务**：逐 owner `SELECT token_hash ... WHERE owner = ? FOR UPDATE`（锁内权威重读——清单来自更早的无锁读，可能过期；锁内值才可信），仍是明文才 `UPDATE` 为摘要；
- **同事务兜底全表 `SELECT ... FOR UPDATE`**：接住清单计算后才出现的 `#old` 明文行（rotate 抢先提交且其主行原本已是摘要、不在 pending 清单的场景）；
- **锁序 = rotate 锁序**（主行在前、`#old` 在后，各段内字母序）——`rotate_tx` 先 `FOR UPDATE` 主行再 DELETE/INSERT `#old`，双方加锁顺序一致，不可能成环死锁（注意 DB 索引序 `#old` 排在主行**前**，故必须显式排序，不能依赖扫描序）；
- **不是条件 UPDATE**：条件 UPDATE（CAS）在"读-写窗口"上仍有丢失更新（读到旧值、rotate 提交后 CAS 未命中则跳过看起来安全，但 rotate 搬去 `#old` 的旧明文与主行的时序组合仍有缝隙），且无法在锁内拿到权威值。行锁 + 锁内重读使"迁移读 → rotate 写 → 迁移覆盖"在物理上不可能：迁移持有行锁期间 rotate 的 `find_by_owner_for_update` 阻塞，rotate 提交后迁移锁内重读看到的一定是 rotate 后的值。
- **双方言**：`SELECT ... FOR UPDATE` 在 MySQL InnoDB（锁定读在 RR 下也读最新已提交版本）与 PostgreSQL 语义一致，零方言专有 SQL；
- **失败语义**：任一步失败整体回滚（all-or-nothing），无部分转换；重复执行第 2 轮 pending 即空；连续 3 轮仍有明文 → fail-closed 报错不建 marker（怀疑 pre-V008 旧二进制并发写入）。

## 5. MySQL / PostgreSQL 验证证据

新增 `bootstrap_v008_concurrency_test.rs`（MySQL）与 `bootstrap_v008_concurrency_pg_test.rs`（PG）各 6 例，全部**确定性**（无 sleep 制造竞态；"阻塞"断言由行锁保证，有界轮询只观测）：

| 场景 | 用例 | MySQL | PG |
| --- | --- | --- | --- |
| A：迁移读旧 token → rotate 写入 → 迁移继续 | `v008_locked_read_sees_rotated_value_not_stale` | ✅ | ✅ |
| A-block：迁移函数真实申请行锁 | `v008_conversion_actually_takes_row_locks` | ✅ | ✅ |
| A'：`run_rust_step` ⊗ `rotate(grace=3600)` 并发终态不变式 | `v008_full_run_concurrent_with_rotate_keeps_both_credentials` | ✅ | ✅ |
| B：rotate(grace>0) → V008 → 新旧凭证均认证、全表无明文 | `v008_after_rotate_preserves_new_and_grace_credentials` | ✅ | ✅ |
| C：重复迁移 ×3 快照逐字节一致、认证一致 | `v008_repeated_runs_leave_data_unchanged` | ✅ | ✅ |
| D：多 owner（含 `#old`）独立映射无交叉 | `v008_multi_owner_rows_map_independently` | ✅ | ✅ |

场景 A 的机制：测试事务以迁移同款语句 `FOR UPDATE` 锁内读 → 同事务内模拟 rotate 写入（未提交）→ spawn 真实迁移函数 → 断言其在持锁期间**不完成**（锁语义存在性证明）→ 提交 rotate 写入 → 迁移锁内重读看到新摘要值 → **跳过**，断言列值 = rotate 后摘要（无陈旧覆盖）+ 新 token 可认证、旧 token miss。

**突变验证**（审查重点 2）：把迁移的锁内读临时改为无锁读（模拟"条件 UPDATE 假装解决"的回归）→ 场景 A 确定性变红（`migration must NOT overwrite the rotated credential with a stale digest`），其余 5 例不受影响；还原后 6/6 绿。证明该测试对"锁内读"回归具有敏感性。PG 侧共用同一生产函数，锁语义由 A/A-block 用例在 PG 上独立复验。

grace `#old` 行处理（审查重点 2 的后半）：场景 B 显式构造 pre-V008 形态（`#old` 行 = 旧**明文**），迁移后 `#old` = 旧明文的摘要、宽限期内旧 token 认证到 `X#old`；场景 A' 的并发交错两种次序收敛同一终态（main=digest(new)、`#old`=digest(old)）。

## 6. P2-01：seed 文件权限验证

- `create_seed_file_exclusive`：`OpenOptions::create_new + write`，`#[cfg(unix)] mode(0o600)`——权限在**创建时**即为 0600（umask 只能收紧，组/other 位从未被请求；无"先宽松再 chmod"窗口）。
- **绝不覆盖已有凭证文件**：`create_new` 独占；测试断言已存在文件内容一个字节不动且返回 `Ok(false)`。
- **并发创建语义明确**：败者收到 `Ok(false)` → 读取胜者文件并按其内容 seed（胜者已按同一文件 seed，双方一致）；读取失败 fail-closed 报错。
- Windows：`mode()` 仅 unix 编译；Windows 走 `create_new`（ACL 继承目录默认），不引入 unix 专用失败路径。
- 测试：`create_seed_file_exclusive_creates_with_content` / `create_seed_file_exclusive_never_overwrites_existing_file` / `created_seed_file_has_0600_permissions`（unix-only，本机 Windows 不执行，由 CI Linux runner 执行）+ 集成侧生成文件 0600 断言（unix）。

## 7. P2-02：Bash / PowerShell 一致性验证

统一语义：未设置 / 已设置但**空串** → 未配置；非空 → 已配置。三种情形全部覆盖（`examples/tests/test-start-prechecks.sh`，34 例 = 2 部署单元 × 2 脚本 × 9 场景，stub `docker` 命令 + 临时沙盒跑**真实脚本**）：

| 场景 | bash | powershell |
| --- | --- | --- |
| required env 不存在 → 拒绝 | ✅ | ✅（原 `Test-Path env:` 对空串误放行，已修） |
| required env 存在但空串 → 拒绝 | ✅ | ✅（同上，本任务修复点） |
| `__SET_BY_OPS__` 占位 → 拒绝 | ✅ | ✅ |
| legacy CSV env 非空 → 拒绝 | ✅ | ✅（原"存在即拒"，改为与 bash/Rust 一致的"非空才拒"） |
| legacy CSV env 空串 → 放行到 up | ✅ | ✅ |
| seed 文件缺失 → 拒绝并指引 | ✅ | ✅（ps1 原本也有，一并验证） |
| seed 含 `CHANGE_ME*` 占位 → docker up 前拦截 | ✅（新增） | ✅（新增） |
| seed 多 owner 共用 token → docker up 前拦截 | ✅（新增） | ✅（新增） |
| 全部正常 → 预检通过到达 `compose up` | ✅ | ✅ |

结果：**34/34 通过**（Windows 10 宿主，Git Bash 5.x + Windows PowerShell 5.1）。失败用例的脚本消息均不含 token 值。

## 8. 全部测试结果

| 项 | 结果 |
| --- | --- |
| `cargo test -p token_service --lib`（默认 features） | 126 passed / 0 failed（P1-01 +13、P2-01 +3、含泄漏回归断言） |
| `cargo test -p token_service --lib --features postgres` | 126 passed / 0 failed |
| token-service 全量集成（默认 features，共享 MySQL 127.0.0.1:33306，`-j4`） | exit 0，全部 target 0 failed（含新并发 6 例、seed 配置 7 例、consumer_grant_matrix 2/2） |
| token-service 全量集成（`--features postgres`，共享 MySQL + 共享 PG `TEST_PG_URL`，`RUST_TEST_THREADS=2`） | exit 0，36 target ok，**375 passed / 0 failed**（含 PG 并发 6 例） |
| 脚本预检套件 | 34/34 |
| `cargo fmt --all --check` | ✅ |
| `cargo clippy -p token_service --all-targets`（含 `--features postgres`） | 0 warnings |
| `check-service-standard` / `check-spec` / `contracts-gen --check` / `check-db-naming` | ✅ / ✅ / ✅ / ✅ |
| `dump-openapi-specs.js` + `git diff --exit-code services/*/openapi.yaml` | 无漂移 |

本机环境说明（如实）：

1. **testcontainers 本机不可用**（历史已知）：`api_key_auth_test` 在未设 `TEST_MYSQL_HOST/PORT` 时回退 testcontainers 失败（5 例）——补共享 MySQL env 后通过，非代码问题。
2. **共享库负载 flaky**：PG 全量首跑曾出现 bootstrap_token_admin_test 3 例失败（每轮失败用例不同），单独重跑 23/23 绿——共享实例高负载所致，与改动无关；最终串行单遍全量 exit 0（375 绿）。
3. 0600 权限断言（unix-only）本机 Windows 不执行，由 CI Linux runner 执行（`test-services` / `test-logic` 阶段的 lib 测试）。

## 9. CI workflow 与 job 结果（第一轮，代码终态）

分支推送后触发 5 个 workflow（分支 `fix/consumer-bootstrap-fix2` 不能直接触发
`push: [main, develop]`；经 base=main 的 CI-only Draft **PR #40** 的
`pull_request` 事件触发——Public Release 在 pull_request 事件下 `contents: read`
且全部发布 job 限定 `push + v* tag`，PR 下全跳过，无发布动作）：

| Workflow | Run ID | 结论 | 关键 job |
| --- | --- | --- | --- |
| Database Dialect Matrix | 46567884315 | ✅ success | test-sqlite / **test-mysql** / test-postgres / test-services / **test-services-postgres (token)** / (iam) / (rest) — 7 job 全绿；token 组执行了本任务新增的 MySQL + PG V008 并发测试 |
| Logic Tests (no infra) | 46567883986 | ✅ success | test-logic |
| Core Rust Crate Tests | 46567884102 | ✅ success | libs 全绿 |
| OpenAPI Generation Validation | 46567884010 | ✅ success | 无漂移 |
| Public Release (PR 模式) | 46567884147 | ✅ success | 发布 job 全部按设计跳过 |

5/5 workflow success，无 skip 掩盖（job 级核对如上）。

## 10. CI SHA 与代码 tip 对照

- 代码终态 tip：`6ff82b9f2741643dca91d6028d2fafd49a8fd026`（commit `cbb80f06`
  P2-02 之后、本报告文档 commit 之前）。
- 第一轮全部 5 个 CI run 的 `headSha` = `6ff82b9f2741643dca91d6028d2fafd49a8fd026`
  = 代码 tip，**完全一致**（`gh run list` 核对）。
- 本报告文档 commit 只追加 `.md` 文件，不触代码；推送触发的第二轮
  synchronize run（同 5 workflows）结果见 **PR #40 checks**，其 `headSha`
  即本 commit SHA，代码树与 `6ff82b9f` 仅差本报告文件。

## 11. 剩余风险

1. **迁移锁等待**：迁移事务持锁期间，并发的 rotate / 状态变更会短暂阻塞（行数 ≤ 两位数、转换耗时毫秒级；InnoDB 锁等待上限 50s，正常远小于此）。若运维在迁移窗口高频 rotate 会出现等待，无死锁（锁序一致）。
2. **无 DB 唯一约束兜底重复 token**（见 §3 说明，属裁决范围；若复审认为需要，可加 V009 唯一索引——存量明文行需先迁移，建议另立任务）。
3. **空白串边界**：bash/ps1 对"仅空白字符"的 env 值按"已配置"处理（`-n`/`Length>0`），Rust `SeedConfig` trim 后视为未设置——仅影响 legacy CSV 提示路径与 dev 开关的极端配置，两脚本之间一致，本任务未扩大处理。
4. `start.ps1` 的 token 正则按 JSON 字符串字面量解析（`"token"\s*:\s*"..."`），不含转义感知；合法 seed 文件的 token 不含需转义字符（格式校验禁止空白/控制字符），不影响本预检的判定面。

## 12. 不在本任务范围内的问题

1. `infrastructure/lmms-dev` 的 dev 栈仍用 `ALLOW_DEV_DEFAULT=true`（无 seed 文件）——FIX1 既定行为，未改。
2. `mysql-replica` 等历史部署文档中的旧 CSV 引用未逐一清理（PR #30 已声明下线）。
3. 交付报告未自动化接入 CI（脚本预检套件当前为本地/手动执行；若需 CI 化建议单独任务，因为 runner 需 Windows PowerShell 或 pwsh）。

## 13. Commit 列表（基于 1725c4aa）

1. `4b63089d` fix(token-service): seed parse rejects duplicate tokens, placeholders and bad formats (P1-01)
2. `97956804` fix(token-service): V008 digest migration runs under row locks — race-free with rotate (P1-02)
3. `3dfaa232` fix(token-service): seed file created exclusively with 0600, concurrent loser adopts winner (P2-01)
4. `cbb80f06` fix(examples): unify bash/powershell precheck semantics, fail fast on seed placeholders and shared tokens (P2-02)
5. （本 commit）docs(delivery): FIX2 报告（含 CI 证据）

## 14. 交付物

- Review 目标 PR（stacked）：**https://github.com/luqizheng/lmms/pull/39**（Draft，base = PR #38 分支，未合并）
- CI 触发载体 PR：https://github.com/luqizheng/lmms/pull/40（Draft，base = main，**仅供触发 CI，请勿 review/merge**；分支含 #38 的提交，对 main 不可直接合并）
- 最终代码 tip：`6ff82b9f2741643dca91d6028d2fafd49a8fd026`
- 报告路径：`WP-LMMS-CONSUMER-BOOTSTRAP-FIX2-DELIVERY.md`（仓库根）
- 尚未解决的问题：§11 剩余风险 4 项 + §12 范围外 3 项

## 15. 提交前自查

- [x] diff 逐文件复核（13 文件，1745+/55-）
- [x] 无真实 seed / token 入库（示例与测试值全部为占位；`git grep` 复核）
- [x] 未修改禁止范围：bootstrap API 契约、JWT 授权矩阵、明文只返回一次、其他迁移（V001–V007 未动）、其他 PR/分支
- [x] fmt / clippy / 5 门禁全绿
- [x] 测试结果可追溯（上表 + commit 内测试文件）
