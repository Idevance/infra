# 05. 服务身份与服务间鉴权

## 5.1 为什么要区分两种 Token

| 项目 | 用户 JWT | service-jwt |
|---|---|---|
| 主体 | 用户 | 调用服务 |
| 代表谁 | 当前登录用户 | 某个后端服务 |
| Audience | 用户 API 的 audience | 目标服务 audience，例如 `file-service` |
| 使用位置 | 用户访问业务 API | 后端服务间调用 |
| 是否可放浏览器 | 按用户 token 安全模型处理 | **不允许** |

file-service 当前是明确的内部服务：`/file/*` 要求 `aud=file-service` 的 service-jwt；用户 JWT 会被拒绝。不要尝试从浏览器直接调用 file-service。

## 5.2 Bootstrap 与服务身份

平台采用受控 bootstrap 凭证建立服务身份，再获取目标 audience 的短期 service-jwt。bootstrap 凭证和 audience grant 是两类不同对象：

- **Bootstrap Token 管理（用户管理面）**：Gateway OpenAPI 提供 `/v1/admin/bootstrap-tokens`、`/{owner}`、`/{owner}/rotate`、`/{owner}/status` 等端点。使用有权限的管理员用户 JWT；权限码包括 `TOKEN_BOOTSTRAP_READ/CREATE/UPDATE/DELETE`。创建/轮换响应只返回一次明文 secret，列表/详情不返回明文。
- **Service JWT Audience Grant 管理（用户管理面）**：`/v1/admin/service-jwt-grants` 及其 owner/audience 子路径使用管理员用户 JWT，并检查 `TOKEN_SERVICE_JWT_GRANT_*` 权限码。grant 定义某个服务 owner 可以申请哪个 audience。
- **内部 grant 管理 API**：另有 `/admin/service-jwt-grants*` 路径，要求 `aud=token-service` 的 service-jwt，并且调用主体必须在 `TOKEN_SERVICE_JWT_GRANT_ADMINS` allowlist 中；该 allowlist 为空时 fail-closed。不要将它与上面的 Web UI 用户 API 混淆。
- **内部 Bootstrap Token 管理 API**：同理，`/admin/bootstrap-tokens*`（service-jwt 入口）要求调用主体在独立的 `TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS` allowlist 中（与 grant allowlist 互不通用）；该 allowlist 为空时 fail-closed。变更操作与审计同事务落 `token_bootstrap_token_audit`。
- **服务凭证交换**：服务使用自己的 bootstrap token，通过平台内部约定的 token-service 交换流程取得短期 service-jwt。准确请求路径和字段以当前 `libs/common-jwt` 的 `ServiceJwtCache` 实现及部署配置为准；不要从旧的 OAuth/client_credentials 示例推断。

### 5.2.1 部署期服务身份：JSON 文件注入（推荐途径）

给新服务（如 AI-PM）发放服务身份**不需要**调管理 API，也不在 iam Bootstrap 覆盖范围内（Bootstrap 只初始化首管理员和 LMMS 内部链路）——通过 token-service 的 **JSON seed 文件**声明（env `SERVICE_BOOTSTRAP_FILE` 指向挂载卷内的路径）：

```json
{
  "services": [
    { "owner": "iam-service", "token": "<secret>" },
    { "owner": "notification-service", "token": "<secret>" },
    { "owner": "ai-pm", "token": "<强随机 secret>" }
  ]
}
```

- 文件**存在**：启动时解析、校验、按 owner 幂等补插（已存在的 owner 不覆盖，rotate 过的 token 不受影响）。
- 文件**不存在**：首次启动自动生成（默认 owner 清单 + 每服务一随机 secret）并完成 seed——部署方从文件读取 secret 分发给各服务，随后编辑文件即可追加业务服务（如 ai-pm），重启生效。
- fail-closed（WP-LMMS-CONSUMER-BOOTSTRAP-FIX1 起）：非法 JSON / 空 services / owner 重复或字符非法（1..=64 `[a-zA-Z0-9_-]`）/ token 为空 → **拒绝启动**；`SERVICE_BOOTSTRAP_FILE` 未设置且未显式设 `SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT=true` → **拒绝启动**（内置 dev 默认值仅供 dev 栈显式 opt-in，绝不静默启用）。
- secret 在库中只存 **SHA-256 摘要**（`token_hash` 列；V008 迁移起，存量明文行由迁移自动转换），明文只写 seed 文件、只在 create/rotate 响应出现一次，不进日志；上线后轮换用管理面 API（`/v1/admin/bootstrap-tokens/{owner}/rotate`）——编辑文件对已 seed 过的 owner 不生效。
- 旧 CSV env（`SERVICE_BOOTSTRAP_TOKENS` / `SERVICE_BOOTSTRAP_OWNERS`）已下线：再设置会被拒绝启动并给出迁移指引，把 CSV 对 1:1 迁入 JSON 文件后删除两个 env。

**运维红线（seed 文件）：**

- **不要用"删除文件让它重新生成"的方式换 secret**。文件被删后重启会生成**一批全新的随机 secret**，但已 seed 过的 owner 在库里保持旧值（seed 按 owner 幂等）——拿着重新生成的 secret 去交换 token 的服务会得到 401。换 secret 的唯一正确途径是管理面 rotate API（旧 token 失效、新明文只返回一次）。
- seed 文件按最高敏感级别保护：不提交 Git、不打进镜像、不放对象存储公共桶；宿主侧收紧文件权限（属主限运维账号、建议 0600），备份策略与部署 secret 同级。
- 排查连接问题时可核对三处值是否一致：服务侧配置的 secret ↔ seed 文件中该 owner 的 token ↔ 数据库 `token_bootstrap_tokens`（管理面列表/详情不返回明文，必要时由运维直查库）。

### 5.2.2 全新部署的配置顺序

```text
1. 部署 compose：挂载 seed 文件卷 + SERVICE_BOOTSTRAP_FILE
   （首启自动生成 → 从文件读取各服务 secret 下发给对应服务；追加服务编辑文件后重启）
2. Bootstrap 初始化首管理员（直连 iam-service，见 3.7；与 1 互不依赖）
3. 首管理员登录 → 管理 UI / API 配置 audience grants（如 ai-pm → file-service）
4. 下游服务用分配到的 secret 交换 service-jwt，开始调用
```

grants 没有文件/env 通路（`SYSTEM_GRANTS` 为代码内置的 LMMS 内部链路，有意不可扩展）——新增授权必须走管理面留下审计记录，这是安全边界，不是缺失。

**首批外部消费者授权矩阵**（WP-LMMS-CONSUMER-BOOTSTRAP-FIX1，经管理面创建、逐条授权、无通配）：

| Owner | Audience |
|---|---|
| `ai-pm` | `iam-service` |
| `ai-pm` | `file-service` |
| `ai-pm` | `audit-service` |
| `ai-pm` | `notification-service` |
| `artifact-service` | `file-service` |

矩阵之外的 audience 一律 403（例如 `ai-pm → token-service`、`artifact-service → iam-service`）；撤销（disable）后立即生效。集成测试证据见 `services/token-service/tests/consumer_grant_matrix_test.rs`。

所有管理 API 的确切请求 schema 以 `services/token-service/openapi.yaml` 为准。

## 5.3 服务端调用示意

```text
Business API receives user JWT
          |
          v
Validate user + tenant + resource permission
          |
          v
Business service obtains service-jwt (aud=file-service)
          |
          v
POST /file/upload  Authorization: Bearer <service-jwt>
          |
          v
file-service validates audience and caller
```

业务服务不能把用户身份判断委托给 file-service。调用方必须在通过用户鉴权后，按受信业务上下文填写文件的 user_id 等归属字段；tenant_id 由 file-service 从 service-jwt 的 tid claim 派生。

## 5.4 Rust 服务内部调用

仓库 Rust 服务内部调用与面向外部的 SDK 是不同层次：

- `libs/idevance_common-http` 的 `ResilientClient`：服务端 HTTP 调用能力。
- `ServiceJwtCache`：面向目标 audience 的 service-jwt 缓存/获取。
- 服务代码通过受控 client 发起内部调用。
- 不应在每个业务 handler 中手写 token 获取、缓存、重试和 URL 拼接。

具体构造参数与 trait API 以当前 crate 源码和各服务示例为准；不要复制旧代码片段后假设版本一致。

## 5.5 服务身份管理 UI

适合平台管理员的页面：

- Bootstrap Token 列表：owner、状态、创建/更新时间、过期/轮换元数据（不展示明文）。
- 创建/轮换：明文仅在成功响应时展示一次，要求复制/下载后关闭，不可再次查询。
- Audience Grants：调用服务 → 目标 audience 的授权关系；支持启用/禁用和审计。
- 凭证状态：过期、禁用、轮换窗口、最近使用情况（仅当 API 真正提供时展示）。
- 安全事件：凭证轮换、授权变更、失败调用。

UI 不应提供“任意 audience 全开”的快捷操作。权限码字典中的 `TOKEN_BOOTSTRAP_*` 和 `TOKEN_SERVICE_JWT_GRANT_*` 用于管理这些操作；服务端仍须做授权校验。

## 5.6 绝对不要做

- 不把 service-jwt 放到 localStorage、浏览器 bundle、移动端安装包或公开日志。
- 不使用用户 JWT 访问 file-service 内部 API。
- 不在服务间调用中伪造 `X-User-Id`、`X-Tenant-Id` 等身份头作为认证依据。
- 不使用单一万能 token 访问所有下游服务。
- 不在没有授权记录的情况下扩大目标服务 audience。
