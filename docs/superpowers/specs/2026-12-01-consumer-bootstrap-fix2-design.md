> **FIX5 supersedes the original digest-format and token-length assumptions below:** stored values now use `sha256:<64 hex>`; seed tokens accept 6..=256 characters, including 64-hex plaintext. See `WP-LMMS-CONSUMER-BOOTSTRAP-FIX5-DELIVERY.md`.

# Consumer Bootstrap FIX2：Seed 唯一性 / V008 并发安全 / 文件权限 / 脚本预检一致

> 日期：2026-12-01
> 关联：WP-LMMS-CONSUMER-BOOTSTRAP-FIX1（PR #38）独立复审发现项 P1-01 / P1-02 /
> P2-01 / P2-02
> 范围：`services/token-service`（seed 校验、V008 rust_step、seed 文件创建）、
> `examples/docker-deploy{,-full}`（start 脚本预检、seed 示例文档）
> 不改：bootstrap API 契约、JWT 授权矩阵、明文只返回一次、消费方认证协议、
> 其他迁移

---

## 1. P1-01：seed 解析 fail-closed 强化

### 1.1 现状缺口

`parse_seed_file()` 已拒绝：非法 JSON / 空 services / 重复 owner / 非法 owner
字符 / 空（含全空白）token。未覆盖：

1. **多个 owner 复用同一 token**——一处泄漏即全体沦陷，且无法区分调用方；
2. **未替换的模板占位值**（`CHANGE_ME_strong_random_40chars` 等）——示例
   文件被原样 cp 成生产配置时静默生效；
3. **64 位纯 hex 明文**——V008 后列值即 SHA-256 hex 摘要，这样的明文会被
   `is_sha256_digest` 永久判为"已摘要"，无法通过认证。

### 1.2 设计（集中化真相源 = Rust）

- `is_placeholder_token()`：大小写不敏感，`change_me` 前缀 + 精确
  `__set_by_ops__`（与部署脚本占位约定一致）。规则只在 Rust 维护一份，
  Bash / PowerShell **不重复实现**（脚本只做文件存在性预检 + 指引，
  内容校验由 token-service 启动时 fail-closed 兜底）。
- token 格式：禁止空白/控制字符、长度 ≤ 256、禁止 64 位纯 hex。
- 重复 token 按**实际 token 值**判重（HashSet），重复时报出涉及的两个
  owner + 错误类型，**绝不回显 token 值 / 摘要**。
- dev 默认值路径（`ALLOW_DEV_DEFAULT=true`）不经 `parse_seed_file`，
  `dev-bt-*` 不受影响（不误判为占位值）。

### 1.3 示例文件与指引

JSON 不能带注释 → 两套部署单元各加
`config/token-service/README.md`：说明这是模板、每 owner 独立强随机
token、不得共用、占位值会被程序拒绝。`start.sh` / `start.ps1` 预检
指引文案同步强化。

## 2. P1-02：V008 与 rotate 并发安全

### 2.1 竞态

现实现：无锁读全表 → 内存逐行 SHA-256 → `UPDATE ... WHERE owner = ?`。
rotate 在"读"与"写"之间提交时，迁移用旧值摘要覆盖新 token —— 刚轮换的
凭证失效。

### 2.2 方案：单事务 + 行级锁 + 锁序一致

`v008_digest_bootstrap_tokens` 重写为：

1. 无锁读全表 → 待转换 owner 清单（`!is_sha256_digest`）；
2. 排序：**主行在前、`#old` 行在后**（各段内字母序）——与
   `rotate_tx` 的锁序（先 `FOR UPDATE` 主行、再 DELETE/INSERT `#old`）
   一致，消除死锁环；
3. **单事务**内逐 owner `SELECT ... FOR UPDATE` 重读现值（锁内权威值），
   仍是明文才转换（摘要化 + UPDATE），任一步失败整体回滚——不留部分
   数据被静默破坏；
4. 同事务内全表 `SELECT ... FOR UPDATE` 兜底扫一遍：接住清单计算后才
   出现的 `#old` 明文行（rotate 抢先于主行加锁提交的场景）；
5. 外层有界重扫（≤5 轮；正常第 2 轮即空表返回）；超限 fail-closed 报错
   （怀疑存在 pre-V008 旧二进制并发写入）。

并发语义：迁移持有行锁期间 rotate 的 `find_by_owner_for_update` 阻塞 →
不可能出现"迁移用旧读值覆盖 rotate 新值"。重复执行安全（第二轮全为
摘要 → 跳过）。双方言：`FOR UPDATE` / `SELECT ... FOR UPDATE` 语义一致，
无方言专有 SQL。

### 2.3 确定性测试（无 sleep 竞态，双方言）

新 `bootstrap_v008_concurrency_test.rs`（MySQL）+ PG 对应文件
（`TEST_PG_URL` 未设则 skip，与既有 PG 测试同口径）：

- **A（迁移 ⊗ rotate 竞争，确定性复现）**：测试事务手工执行迁移的锁内
  读（`FOR UPDATE`）→ spawn 真实 `ops::rotate` → 有界轮询断言其**未完成**
  （锁保证的阻塞，非时序竞态）→ 迁移写 + COMMIT → rotate 完成 → 断言
  新 token 认证命中、旧 token 按 grace 生效、无丢失更新。
- **A'（真实函数并发）**：`run_rust_step(V008)` 与 `rotate(grace>0)`
  `tokio::join` 并发——两种交错序的最终态相同（main=digest(new)、
  `#old`=digest(old)），断言不变式。
- **B**：明文行 rotate(grace=3600) → V008 → 新旧 token 均认证、全表
  无明文（64-hex 校验）。
- **C**：混合状态重复跑 V008 ×2 → 全表快照逐字节一致、认证结果一致。
- **D**：多 owner（含一个 `#old` 行）→ 各行映射到自身明文的摘要，无交叉。

## 3. P2-01：seed 文件创建加固

`std::fs::write`（0644 & umask）改为 `create_seed_file_exclusive()`：

- `OpenOptions::create_new + write`，`#[cfg(unix)] mode(0o600)`——创建时
  即最终权限（umask 只会收紧组/other 位，而这些位从未被请求），不先宽松
  再 chmod；
- Windows 不编译 mode（ACL 继承目录默认），不引入 Unix 专用失败路径；
- **绝不覆盖现有凭证文件**：`create_new` 独占；并发创建时败者收到
  AlreadyExists → **采纳胜者文件**（胜者已按其内容 seed）→ 读它失败则
  fail-closed 报错；
- 单测：新建成功且内容正确、已存在时不覆盖返回"采纳"、Unix 权限 0600。

## 4. P2-02：Bash / PowerShell 预检语义统一

统一为：未设置 = 未配置；**已设置但空串 = 未配置**；非空 = 已配置。
（空白串两边一致按"已配置"处理——Bash `-n` 原样语义，Rust 侧 trim 后
视为未设置属既有差异，只影响 legacy CSV 提示路径，不在本轮扩大。）

- `start.ps1`（两单元）：`Test-Path env:$v` → `Get-EnvironmentVariable` +
  空串判定（required env / IMAGE env / legacy CSV 全部统一）；CSV 侧从
  "存在即拒"改为"非空才拒"（对齐 Bash 与 Rust `legacy_csv_present`）。
- `start.sh` 语义已正确（`${!v:-}` 空判），保持不动。
- 预检测试：`examples/` 下新增自包含测试脚本（stub `docker` 命令 + 临时
  目录 + env 矩阵），覆盖：不存在 / 存在但空 / 存在且非空 / `__SET_BY_OPS__`
  / legacy CSV（非空拒绝、空串放行）/ 预检通过到达 up。Bash 与 PowerShell
  两套脚本、两个部署单元全部执行。

## 5. 验证

- 纯单测：`cargo test -p token_service --lib`（seed 校验、占位值、权限）。
- 集成：MySQL 共享实例（127.0.0.1:33306）跑 V008 并发/幂等/多 owner 全套；
  PG（TEST_PG_URL=ci-repair-postgres:5432）同套。
- 脚本预检测试两单元 × 两脚本全绿。
- workspace 相关测试 + CI 门禁（fmt / clippy / service-standard / spec /
  contracts / db-naming / openapi drift）。
