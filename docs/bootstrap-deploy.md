# Bootstrap 部署与恢复指南

> Bootstrap（首初始化）按**单实例、单请求、顺序执行**实现。本文记录
> 设计边界、部署要求与故障恢复路径。

## 1. 设计边界（SIMPLIFY）

- Bootstrap 按**单实例、单请求、顺序执行**实现。
- **不保证**并发 Bootstrap 请求安全；**不保证**多 IAM 实例同时执行
  安全（不存在候选仲裁窗口、执行权/租约/Fencing、应用层事务强制终止
  机制——这些机制已随 SIMPLIFY 移除）。
- 部署约定：只启动**一个** IAM 实例执行 Bootstrap；初始化完成后再
  扩展多实例（Bootstrap 完成后 API 永久 404，多实例共存无影响）。
- 服务器重启**不会**自动恢复：无后台任务、无自动重建。
- 用户再次访问同一 Bootstrap URL 显式触发后，系统读取既有记录、跳过
  已完成 Step、继续未完成 Step。
- 每个 Step 独立完成并立即持久化状态；数据库使用正常的短事务；跨
  服务调用（token-service）在数据库事务之外。

## 2. 密码与安全边界

- Bootstrap API：
  - `GET  /v1/bootstrap/status`（`X-LMMS-Init-Password` Header）。
  - `POST /v1/bootstrap`（同 Header + 首管理员凭据 body）。
- `LMMS_INIT_PASSWORD` 未配置 → Bootstrap API 返回 **404**（不泄漏
  功能存在性）；Bootstrap **完成后**同样 404（永久关闭）。
- Bootstrap Password 只用于 Bootstrap API 鉴权：不落库、不进日志、不
  进入普通配置；普通登录/JWT/权限流程不受 Bootstrap 状态影响。
- 首管理员明文密码**绝不持久化**——只保存 argon2 哈希与 salt。

## 3. 步骤清单（S01–S07）

| Step | 内容 | 事务边界 |
| --- | --- | --- |
| S01 | 默认租户（tenant 1）存在性校验 | 只读 Check |
| S02 | 首管理员创建 + `admin_user_id` 认领 | 单事务（Check→Insert→claim→Verify→Commit） |
| S03 | 首管理员绑定 `platform_admin` | 单事务（Check→Insert→Commit） |
| S04 | 首管理员绑定 `tenant_admin` | 单事务（Check→Insert→Commit） |
| S05 | token-service readiness（内部身份 Check） | 事务外（HTTP） |
| S06 | ensure grant `iam-service → token-service` | 事务外（HTTP，幂等） |
| S07 | ensure grant `notification-service → iam-service` | 事务外（HTTP，幂等） |

- 首管理员唯一性：`iam_bootstrap_init_requests.admin_user_id` 单值列 +
  V012 唯一索引；S02 事务内认领。
- S03/S04 按**持久化的认领**绑定（无凭据恢复：S02 完成后恢复请求无需
  重新提交管理员凭据）。
- 内部身份与 Grant 完全由 LMMS 定义（token-service `SYSTEM_GRANTS`
  单一真相源）；幂等键 = (owner, audience) / owner；AI-PM / 请求方不得
  传入任何内部身份或 Grant 配置。
- ensure-grants 的批量补插在**单个数据库事务**内完成（全成全败，不留
  部分写入；插入后必须核实读回行确为 active 才算成功）。已存在但禁用的
  行上报 conflict、不回滚、不复活。

## 4. 状态持久化与恢复语义

- 状态记录：`iam_bootstrap_init_requests`（单实例语义下至多一条活动
  记录）。
  - `status`：`running` / `failed` / `completed`。
  - `steps` JSON：每个 Step 的 `pending/running/completed/failed` +
    attempts；每完成一个 Step **立即持久化**。
  - `admin_user_id`：S02 认领的首管理员（V012）。
- 恢复流程（用户显式 POST 同一 URL）：
  1. 读取既有记录；`completed` → 404；`running/failed` → 继续。
  2. 跳过 `completed` Step，从未完成 Step 顺序执行。
  3. S02 已完成 → 不需要凭据（按 `admin_user_id` 绑定）；S02 未完成 →
     必须重新提交凭据。
  4. Check-first 幂等：对象已存在且属性一致 = 恢复成功（COMMIT 结果
     不明确的 Step 不会被标记完成——以实际对象状态为准重新检查）。
- 步骤失败：记录 `failed` + 安全错误摘要（`last_error`，只含错误码
  级别信息），已完成步骤保留；用户修复问题后显式重试。失败状态的
  持久化本身失败时，请求返回**内部错误**（不伪装成普通业务失败），
  error 日志带 request_id / 步骤 / 失败摘要——绝不静默吞掉；持久化
  更新 0 行同样按异常处理并回查原因（记录不存在 / 状态不符）。
- 属性冲突（对象已存在但不符合预期）：报告冲突，**不得静默覆盖**；
  已认领的管理员身份不允许被不同用户名/密码替换。

## 5. 数据库（MySQL / PostgreSQL 一致）

- V011：`iam_bootstrap_init_requests`（status / steps / started_at /
  finished_at / last_error / created_at / updated_at）。
- V012：`admin_user_id VARCHAR(36)` + 唯一索引
  `uk_iam_bootstrap_admin_user`。
- 迁移 forward-only；仅在未合并分支上直接调整了未发布的 V011/V012
  （移除了并发仲裁结构：gate 控制行、execution_owner、execution_epoch、
  lease_expires_at、winner_request_id）。

## 6. 部署核对清单

1. 设置 `LMMS_INIT_PASSWORD`（强随机值；仅部署方持有）。
2. 启动**单个** IAM 实例（完成后再扩容）。
3. token-service 必须已启动并完成自身 seed（S05–S07 依赖其内部
   readiness / ensure-grants 端点与 service-jwt 鉴权）。
4. `TOKEN_SERVICE_URL` 指向 token-service。
5. `POST /v1/bootstrap`（带 `X-LMMS-Init-Password` 与首管理员凭据）。
6. 失败时按 `GET /v1/bootstrap/status` 的 Step 视图定位问题，修复后
   重新 `POST`（无需重提凭据，若 S02 已完成）。
7. 完成后从部署配置中移除 `LMMS_INIT_PASSWORD`（可选但推荐——移除后
   Bootstrap API 恒为 404）。

## 7. 排查

| 现象 | 定位 |
| --- | --- |
| POST/GET 均 404 | `LMMS_INIT_PASSWORD` 未配置，或 Bootstrap 已完成 |
| 403 | Header 缺失或密码不匹配 |
| S05–S07 `dependency_unavailable` | token-service 不可达 / readiness 未就绪 / service-jwt 失败；修复后重新 POST |
| `step_conflict` | 对象已存在但属性不一致（用户名被占用 / 角色被禁用 / 认领缺失 / 认领用户被删）；按摘要人工处理 |
| 409 `db_lock_timeout` | 数据库原生锁等待超时——重试同一 URL 即可（事务已回滚，无副作用） |
| 恢复后仍失败 | 检查 `iam_bootstrap_init_requests.steps` JSON 与 `last_error`；人工修复对象后重试 |
