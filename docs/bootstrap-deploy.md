# LMMS Bootstrap 部署契约（内部服务身份与初始化顺序）

> 适用范围：首次部署 LMMS（空数据库）并执行平台 Bootstrap 初始化。
> 设计基线：`docs/superpowers/specs/2026-11-28-bootstrap-concurrency-control-design.md`（PR #25）。
> 本文档不包含任何真实 Token、密码或密钥。

## 1. 职责边界（权威责任方）

| 资产 | 权威创建方 | Bootstrap 中的角色 |
| --- | --- | --- |
| 内部服务身份（`token_bootstrap_tokens`，owner + bootstrap token） | **token-service 启动 seed**（`SERVICE_BOOTSTRAP_TOKENS` / `SERVICE_BOOTSTRAP_OWNERS` env CSV，或留空走内置 dev 默认值） | **不创建、不覆盖**。S05 仅 readiness 校验 |
| 系统授权关系（`token_service_jwt_grants`，code-owned 清单） | **token-service 启动 seed**（`ensure_system_grants`）+ `/internal/bootstrap/ensure-grants` 幂等补插 | S06/S07 幂等 ensure（缺失才插，`system_managed = TRUE`） |
| 首管理员（用户 + platform_admin + tenant_admin） | **iam-service Bootstrap 执行**（S02-S04） | 创建 + 数据库级唯一认领（`admin_user_id`） |

内部授权关系的单一真相源是 token-service 源码中的 `SYSTEM_GRANTS` 常量
（`services/token-service/src/models/service_jwt_grant.rs`）；请求方（含
AI-PM）不得传入任何拓扑。

## 2. 首次部署前必须准备的环境变量

token-service：

| 变量 | 说明 |
| --- | --- |
| `SERVICE_BOOTSTRAP_TOKENS` | 服务 bootstrap token CSV（顺序与 OWNERS 一一对应）。**必须包含 `iam-service` 与 `notification-service` 两项**；缺失 iam-service 时 token-service 拒绝启动（fail-closed）。留空时使用内置 dev 默认值，**仅限开发环境** |
| `SERVICE_BOOTSTRAP_OWNERS` | owner 名 CSV，与 TOKENS 等长；长度不等 → 拒绝启动（fail-closed） |

iam-service：

| 变量 | 说明 |
| --- | --- |
| `SERVICE_BOOTSTRAP_TOKEN` | iam-service 自己的 bootstrap token（与 token-service 的 CSV 中 `iam-service` 项相同值） |
| `LMMS_INIT_PASSWORD` | Bootstrap API 专用密码。**未配置 → Bootstrap API 返回 404（功能关闭）**；Bootstrap 完成后同样 404。只用于 Bootstrap API，不得用于登录或服务间认证 |

notification-service：

| 变量 | 说明 |
| --- | --- |
| `SERVICE_BOOTSTRAP_TOKEN` | notification-service 自己的 bootstrap token（与 CSV 中对应项相同值） |

三个服务的 token 值必须来自同一份部署配置（同一 CSV 的对应项）；值不一致
会在 token-service 验证 token 时以 401 暴露（不会静默降级）。

## 3. 启动顺序与依赖

```text
MySQL/PostgreSQL + Redis
        │
        ▼
token-service        ← 必须最先就绪：启动时 seed 身份 + 系统 Grant，
        │               校验 iam-service 主体存在，缺任何一项拒绝启动
        ▼
iam-service          ← 启动即拉 JWKS（30s 重试窗口）；迁移自动应用 V001~V012
        │
        ▼
（其他服务 / api-gateway）
        │
        ▼
用户访问 Bootstrap API（POST /v1/bootstrap，携带 X-LMMS-Init-Password）
```

- `docker compose` 中 gateway 已 `depends_on: token-service`；建议以
  `docker compose up -d token-service` 先行或整体 `up` 后对 iam 执行健康
  检查再发起 Bootstrap。
- token-service 未就绪时发起 Bootstrap：S05 失败（依赖不可用，HTTP 502），
  已完成步骤保留；**不会自动重试**——待 token-service 就绪后由用户再次
  访问同一 Bootstrap URL 显式恢复（设计 Q7/Q8）。

## 4. Bootstrap Step 与内部身份的关系（S05 职责）

- **S05 `internal_identities` 是 readiness / verify 步骤，不创建身份**。
  身份的实际创建发生在 token-service 启动 seed（第 1 节）；这是唯一责任
  方，避免 Bootstrap 与启动机制竞争创建同一 owner（重复身份/冲突凭据）。
- S05 检查项：`iam-service`、`notification-service` 两个 owner 在
  token-service 中存在且 `status = 'active'`（内部清单 = `SYSTEM_GRANTS`
  owner 并集，代码持有，不来自请求）。
- S06/S07 调用 `POST /internal/bootstrap/ensure-grants`（service-jwt
  `aud=token-service` 准入）：幂等补插缺失的系统 Grant；**已存在但被禁用
  的行不复活**，以 conflict 上报，Bootstrap 该步骤失败（fail-closed）。
- 全部 7 个 Step 完成后 Bootstrap 总状态 `completed`，接口永久 404。

## 5. 内部身份缺失 / 冲突的排查与恢复

| 症状 | 根因 | 处理 |
| --- | --- | --- |
| Bootstrap S05 失败，`last_error = "required service identity not ready"` | token-service 未启动、迁移未跑、或 `SERVICE_BOOTSTRAP_TOKENS/OWNERS` 漏配对应 owner | 1. 检查 token-service 健康与启动日志；2. 补齐 env CSV 后重启 token-service（per-owner 幂等补插，不影响已存在身份）；3. 用户再次访问 Bootstrap URL 恢复 |
| token-service 启动即退出，日志 `service-jwt grant principal validation failed` | CSV 中缺 `iam-service` 主体 | 补齐 CSV（iam-service 必须在列）后重启 |
| token-service 启动即退出，日志 `resolve seed pairs failed` | TOKENS 与 OWNERS 长度不等 | 对齐两个 CSV 后重启 |
| S06/S07 失败，`last_error = "step_conflict"` | 系统 Grant 已存在但被人工禁用 | 确认禁用是否人为意图：若误禁，人工将 `token_service_jwt_grants` 对应行恢复 `status='active'`（system_managed 行受管理面 API 保护，需 DBA 直接处置），再恢复 Bootstrap |
| Bootstrap 完成后需要轮换服务 token | 与 Bootstrap 无关 | 走 token-service 既有 rotate 管理接口（`/admin/bootstrap-tokens/{owner}/rotate`），Bootstrap 不参与轮换 |

## 6. 密钥轮换与冲突处理边界

- Bootstrap **不做**任何凭据生成、轮换或返回：S05 只读，S06/S07 只补插
  Grant 行（无凭据材料）。服务凭据轮换走既有管理面。
- `system_managed = TRUE` 的 Grant 行不受普通管理面 CRUD 影响
  （条件 UPDATE/DELETE 在 SQL 内原子保护）；人工禁用/恢复属于 DBA 直接
  数据库处置，处置期间 Bootstrap 对应步骤 fail-closed。
- 内部身份（bootstrap token）在两个服务侧值不一致时，唯一表现是
  service-jwt 签发 401；修正部署配置使两侧同源即可，无需 Bootstrap 参与。

## 7. 全新部署验证

集成测试 `services/token-service/tests/bootstrap_fresh_deploy_test.rs`
覆盖：全新空库 → 启动 seed（身份 + Grant + 主体校验）→ readiness 全绿 →
ensure-grants 幂等且无冲突 → 禁用行以 conflict 上报且不被覆盖 → 身份缺失
被 readiness 暴露 → iam 主体缺失时启动校验拒绝 → 二次启动 seed 幂等。

## 8. 更新记录

- 2026-11-28（WP-BOOTSTRAP-01-R1 / P2-01）：初版。明确 S05 readiness 职责
  与 token-service 启动 seed 的权威创建责任，补齐排查/恢复路径。

## 9. 数据库锁等待有界化与租约语义（R2 补充）

### 9.1 超时参数

| 项目 | PostgreSQL | MySQL |
| --- | --- | --- |
| 锁等待超时 | `SET LOCAL lock_timeout = '5s'`（事务级，随事务结束自动失效） | `SET innodb_lock_wait_timeout = 5`（会话级，事务结束前还原 `DEFAULT`） |
| 语句超时 | `SET LOCAL statement_timeout = '10s'`（事务级） | 无语句级等价物；由**事务总时长 watchdog** 强制（见 9.4） |
| 事务总时长上限 | 各语句受 statement_timeout 约束 | `TX_TOTAL_TIMEOUT_SECS = 15`（watchdog `KILL CONNECTION` 数据库端强制） |
| 超时值来源 | 代码常量 `LOCK_WAIT_TIMEOUT_SECS = 5` / `STATEMENT_TIMEOUT_SECS = 10`（`executor.rs`）；总时长 `guard::TX_TOTAL_TIMEOUT_SECS` | 同左 |
| 生效位置 | 每个 Bootstrap 事务的 `BEGIN` 之后、任何 `FOR UPDATE` 之前（`executor::apply_bounded_timeouts`） | 同左；watchdog 在 `guard::BoundedTx::begin` 时武装 |

设置时机保证：先设置后取锁——锁等待从第一条锁语句起就有界。不修改数据库
实例级全局参数；`SET LOCAL` 随事务结束自动失效，MySQL 会话变量由事务守卫
（`guard::BoundedTx`）在提交前显式还原。

### 9.2 超时后的行为

- 事务回滚（显式 ROLLBACK，无部分业务写入；watchdog 路径由数据库服务器端
  回滚——`KILL CONNECTION` 终止执行中语句并回滚整个事务、释放行锁）；
- 锁等待/语句超时/事务总时长超限统一映射为**可重试**的 HTTP 409（错误摘要
  `bootstrap database lock wait timeout; retry recovery`），不写入
  failed 状态、不误标 completed、不遗留错误的 owner/epoch；
- 用户再次访问同一 Bootstrap URL 即可重新竞争执行权（Q7/Q8）。

### 9.3 租约与业务事务的语义（正式定义）

1. 租约（`lease_expires_at`，90s）只控制**新执行者能否 claim**，不是业务
   事务的看门狗；
2. 业务事务在取得 request 行锁**之后**用锁后数据库当前时间（PG
   `clock_timestamp()` / MySQL `NOW(6)`，非事务开始时间）校验 owner /
   epoch / status / lease——通过即可在该事务的有界时间内完成；
3. 新执行者不能绕过尚未结束的业务事务并发执行同一 Step（claim 需要同一
   行的排他行锁）；
4. 旧事务在租约过期后仍持锁时，新执行者的 claim 要么等待其结束，要么在
   5s 锁超时后回滚——不会产生双执行者；
5. 旧事务提交后，新执行者读到最新行（epoch 已变）；旧执行者的后续写入被
   owner/epoch fencing 拒绝；
6. 超时必须回滚，不能通过延长租约替代数据库事务超时。

### 9.4 MySQL 事务总时长上限、watchdog 状态机与独立终止通道
   （R3 引入 / R4 管理通道 / R5 生命周期监督重设计）

**事务总时长由数据库端强制，不依赖客户端超时**：

- `guard::BoundedTx`（所有 Bootstrap 事务的统一生命周期守卫）在 `BEGIN`
  后武装 watchdog（15s，远小于 90s 租约）；到期仍未确认终态时，经
  **独立管理通道**发送 `KILL CONNECTION <victim>`——MySQL 服务器端终止
  执行中的语句、回滚整个事务、释放行锁（真机实证：`innodb_trx` 清空、
  锁立即可获取、客户端收到连接断开）。
- MySQL `SET_VAR` 优化器 hint 对 `innodb_lock_wait_timeout` **无效**
  （真机实证），会话级 SET 不可避免——因此有下述连接生命周期管理。

**watchdog 生命周期状态机（R5 重设计）——watchdog 从不被 abort**：

```text
RUNNING ──finish CAS──▶ COMMITTING ──COMMIT Ok CAS──▶ COMPLETED
RUNNING ──finish CAS──▶ ROLLING_BACK ──ROLLBACK Ok CAS──▶ COMPLETED
RUNNING ──Drop──▶ ABANDONED ──deadline(+stale trx)──▶ TIMED_OUT ──KILL 确认──▶ KILLED
                                     │            └─事务已随归还链结束──▶ COMPLETED (NOOP)
COMMITTING/ROLLING_BACK ──Drop(收尾中断)──▶ ABANDONED ──同上裁决──▶ …
COMMITTING/ROLLING_BACK ──deadline+宽限超时──▶ TIMED_OUT ──同上──▶ KILLED/UNKNOWN
TIMED_OUT ──KILL 无法确认──▶ TERMINATION_UNKNOWN
```

- **R5-01/P1-01（收尾阶段监督）**：`finish()` 赢得
  `CAS(RUNNING → COMMITTING|ROLLING_BACK)` 后**不再 abort watchdog**——
  CAS 只授予收尾仲裁权，restore/COMMIT/ROLLBACK 的任意 await 仍可能被
  cancel/panic；watchdog 由独立 Tokio task 持有、监督整个事务生命周期，
  只在终态确认（业务方 `CAS(FINISHING → COMPLETED)` 并 Notify，或自身
  KILL 流程完成）后退出。收尾阶段被取消/panic → Drop
  `CAS(FINISHING → ABANDONED)`（收尾中断，结果未知）→ watchdog deadline
  后按滞留事务裁决（stale → KILL+KILLED；事务已随归还链结束 → NOOP+
  COMPLETED）。宽限语义：deadline 恰落在此时的收尾（毫秒级正常，卡满
  5s 宽限=收尾卡死）→ watchdog `CAS(FINISHING → TIMED_OUT)` → KILL
  （COMMIT 已达服务器则事务行消失 → NOOP；未达 → 强制回滚）——结果
  未知的提交交给幂等恢复协议裁决，绝不伪装成功。
- **R5-02/P1-02（循环状态决策）**：deadline 处理为
  `loop { load → 决策 }`——CAS 失败（Drop 并发翻转 ABANDONED、业务方
  并发取得收尾权）一律重读重判，禁止一次 load+一次 CAS 失败就退出。
  `RUNNING/ABANDONED` 均可被夺权（ABANDONED 先做滞留事务校验防误杀）；
  `COMMITTING/ROLLING_BACK` 进入监督宽限；`COMPLETED/KILLED/UNKNOWN`
  终态退出；`TIMED_OUT` 防御性退出。等待用 `select!(deadline, Notify)`
  ——通知丢失只延迟 watchdog 退出，不缺失监督。
- **终态唯一裁决**：`CAS(FINISHING → COMPLETED)` 失败的唯一可能是宽限
  到期 watchdog 夺权的毫秒级竞态——此时 COMMIT 可能已在服务器完成而
  连接被 KILL，客户端收到终止错误（非 Ok），重试经幂等恢复协议
  （Check-first + 唯一约束 + admin 认领单值列）对权威状态裁决。

**独立管理通道（R4-02 / R5-05 保持）**：KILL 与终止确认**不经业务连接
池**——`guard::init_mgmt_pool` 建立独立管理池（同一数据库 URL/凭据，
max=min=1、acquire 超时 3s、断线由池自动有限重建）；服务启动时接线
（`db::connect`），未初始化时 MySQL 侧 Bootstrap 事务 fail-fast。
KILL 执行限时 3s、最多 3 轮；每轮后 **processlist + innodb_trx 双重
确认**目标终止；**KILL 失败/超时绝不当成功**——无法确认置
TERMINATION_UNKNOWN（内部错误语义 + 结构化日志；目标连接已带未
restore 的会话值，池 `after_release` 基线守卫丢弃，绝不复用）。
`information_schema` 表在 sqlx binary prepare 下带参解析失败
（ER 1054）——查询以数值 conn_id 内联（源自 CONNECTION_ID()，无注入
面）；**prepared 语句执行中 processlist.command 为 "Execute"**（文本
协议为 "Query"）——观测需同时匹配两者（panic 测试的服务端证据）。

**最小权限（部署要求）**：管理通道账号（与业务同一凭据，不引入第二套
秘密）需要 `GRANT CONNECTION_ADMIN ON *.* TO '<db_user>'@'<host>'`
（MySQL 8.0 最小授权）；缺权限时 KILL 报 ER 1095 → 不伪装成功 →
TERMINATION_UNKNOWN（真机测试覆盖）。非 TLS 的 caching_sha2 首次全量
认证需 RSA 交换——部署侧可配置 `ssl-mode=REQUIRED` 规避。

**连接生命周期**（全部由 `BoundedTx` 集中管理）：

1. 正常路径：COMMIT 前先 `SET innodb_lock_wait_timeout = DEFAULT`（恢复
   失败 → 禁止提交 + 管理通道 KILL 淘汰并确认，失败 →
   TERMINATION_UNKNOWN）；
2. 失败路径：ROLLBACK + restore；restore 失败 → 管理通道 KILL 自身
   连接并确认终止；
3. 早退路径（`?` / 取消 / panic，含收尾阶段）：`Transaction::drop` 排队
   ROLLBACK，归还链 flush 送达；flush 被服务器长语句卡住时 watchdog
   滞留事务检测 → KILL 确定性终止；会话变量残留由池 `after_release`
   基线守卫丢弃（drifted 连接绝不进入空闲队列）；
4. 宏（`bounded_exec!`）body 内禁止 `return`；失败分支一律用表达式。

**错误映射（R5-07）**：正常锁等待/语句超时/watchdog 确认终止 →
可重试 409；KILL 已尽力但无法确认终止 → **内部错误语义（500）**
（绝不伪装成可重试成功）；普通数据库故障 → 500；Token Service 不可用
→ 502。结构化日志含 request_id / epoch / connection_id / deadline /
watchdog state / termination attempt / result / confirmation（无任何
秘密）。
