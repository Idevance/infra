# WP-LMMS-CONSUMER-BOOTSTRAP-FIX1：外部消费者服务身份初始化链路修复

日期：2026-12-01 ｜ 分支：`fix/consumer-bootstrap-initialization` ｜ 基线：`54ef3420`（github/main）

## 1. 问题（修复前配置链路）

1. **配置与代码断裂**：PR#30（33110d73）删除了代码对 CSV env
   `SERVICE_BOOTSTRAP_TOKENS` / `SERVICE_BOOTSTRAP_OWNERS` 的读取，但
   `examples/docker-deploy{,-full}` 的 compose 与 `.env.example` 仍在教/传这两个
   env → token-service **静默忽略**，又因 `SERVICE_BOOTSTRAP_FILE` 未设置而
   **静默回退到硬编码 dev 凭证**（`DEFAULT_DEV_BOOTSTRAP`）——生产部署的
   `.env` 里配了强随机 token 也会被忽略，且 `.env.example` 注释还宣称
   "fail-closed 拒绝启动"（与现实相反）。
2. **明文存储**：`token_bootstrap_tokens.token_hash` 列直接存明文 token。
3. **静默 dev 回退**：`resolve_seed_source` 在 FILE 未设置时 warn 后继续用
   内置 dev 默认值——生产可静默带病运行。
4. **rotate 语义缝隙**：`grace=0`（立即失效）不清除上一轮宽限遗留的
   `#old` 行，旧 token 仍可认证到它自己的过期时刻。

## 2. 修复设计

### 2.1 摘要存储（§4）

- 写入路径（seed / create_tx / rotate_tx）统一存 `sha256_hex(plain)`
  （`digest_token`）；列宽 VARCHAR(128) 足够 64 hex，索引/查询 SQL 不变。
- 认证路径（`find_active_owner_by_token`）：先按摘要等值查询，miss 再按
  原始输入兜底查一次（pre-V008 明文行；命中打 warn 提示补迁移）——保证
  迁移失败 / `MIGRATIONS_REQUIRED=false` 的存量库不掉认证。
- 恒定时间比较评估：SQL 参数化等值匹配 SHA-256 摘要。攻击者控制的输入是
  明文，无摘要值则无法构造有意义的时序探测；摘要输出伪随机，B-tree 查找
  时序不泄漏可用于伪造凭据的信息。业界同型（GitHub/GitLab token digest）。
- create / rotate 响应仍明文只返回一次；列表/详情/审计不含 token 或摘要。

### 2.2 V008 数据迁移（双方言）

- `RustMigrationStep::V008BootstrapTokenDigest`（rust_step 先于 SQL 哨兵表）：
  逐行读 `(owner, token_hash)`，64 位纯 hex 视为已摘要跳过，否则覆盖为
  `sha256_hex(原值)`。逐行自动提交 → 中断重跑安全（已转换行自然跳过）。
  不打印任何 token/摘要值。判别可靠性：系统内 token 一律 40 位字母数字，
  不可能是 64 hex。
- 失败语义：rust_step Err → 迁移停机、marker 不建立、可重试；认证兜底读
  保证服务在迁移完成前也可用旧凭证。

### 2.3 fail-closed 配置策略（§3）

`SeedConfig::from_lookup(lookup)` 纯函数解析（测试可注入，不碰进程 env）：

| 场景 | 行为 |
|---|---|
| CSV env 非空 + FILE 未设置 | **Err 拒绝启动** + 1:1 迁移指引 |
| CSV env 非空 + FILE 已设置 | FILE 优先 + warn 提示清理 |
| FILE 设置 | 读文件；缺失自动生成（随机 secret）再 seed |
| FILE 未设置 + `SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT=true` | 内置 dev 默认（warn） |
| FILE 未设置 + 未 opt-in | **Err 拒绝启动** |

`seed_bootstrap_tokens`（进程 env）保持原签名；新增
`seed_bootstrap_tokens_with(pool, &SeedConfig)` 供测试。

### 2.4 部署配置统一（§3）

- 两部署单元 compose：env 换 `SERVICE_BOOTSTRAP_FILE=/app/bootstrap/service-bootstrap.json`
  + `SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT: "false"` + `:ro` bind mount
  `./config/token-service/service-bootstrap.json`；remote/prod overlay 不受影响。
- `.env.example`：删 CSV 聚合行；保留 `*_DEV_BT`（iam/notification 自身调用
  用 `SERVICE_BOOTSTRAP_TOKEN` 单数），注明必须与 seed 文件一致。
- 新增 `config/token-service/service-bootstrap.json.example` 模板（占位值）。
- start.sh / start.ps1：预检 seed 文件存在（缺失 die + cp 指引）；检测旧
  CSV env 非空（die + 迁移指引）。
- lmms-dev：compose 启用 `SERVICE_BOOTSTRAP_FILE=/app/config/service-bootstrap.json`
  （复用现有 `:ro` config 挂载），dev-only seed 文件入库
  （`services/token-service/config/service-bootstrap.json`，值 = 内置 dev
  默认，明确标记非生产）。

### 2.5 P1 Audience Grant

授权机制已存在（`is_allowed` 签发面 fail-closed + grant 管理面 + V006 审计），
不重复实现；以集成测试提供矩阵证据：ai-pm → iam/file/audit/notification、
artifact-service → file 全部可换发；矩阵外（含 token-service 自身）403；
disable 立即生效；create 走管理面 ops（`system_managed=false`）同事务落审计。

## 3. 测试

- 纯单测（lib）：digest 向量/判别、SeedConfig 策略矩阵 6 例。
- 集成（共享 MySQL）：`bootstrap_seed_config_test`（7 例：消费者 seed、
  幂等不覆盖、文件自动生成、摘要落库、V008 转换+幂等、明文兜底、端到端）；
  `bootstrap_digest_auth_test`（4 例：create 摘要+JWT 换发、rotate 宽限/
  立即失效、disable+401 不回显、seed 全链路）；`consumer_grant_matrix_test`
  （2 例：矩阵授权/拒绝+审计、撤销即停发）。
- 既有测试适配：`bootstrap_fresh_deploy_test` / `service_jwt_test` 的 dev
  seed 显式 `SeedConfig::dev_default()`；`rotate grace=0` 语义按新契约断言。
- 部署验证：2 单元 × 3 模式 compose config；start.sh 预检三场景（seed 缺失
  die / CSV die / 正常通过）双单元实测。
