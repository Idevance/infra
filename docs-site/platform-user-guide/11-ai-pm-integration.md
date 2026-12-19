# 11. AI-PM 等上层平台集成指南

## 11.1 集成原则

将 LMMS 视为平台基础能力提供方；上层平台保留自己的领域模型、业务授权和 UI 状态。LMMS 负责身份和基础服务，不替代 AI-PM 的项目、需求、任务、Agent、审批或知识库模型。

**AI-PM 不承担平台初始化（Bootstrap）职责**：全新 LMMS 部署的首管理员由部署运维通过 Bootstrap API 创建（[3.7](./03-user-authentication.md#37-bootstrap全新部署初始化首管理员)、仓库 `docs/bootstrap-deploy.md`）。该接口需要部署方持有的 `LMMS_INIT_PASSWORD`，且直连 iam-service、不经网关，SDK 亦不提供该方法——AI-PM 不应持有该密码，也不应把"初始化平台"做进自己的启动流程。AI-PM 的集成前提是：平台已完成 Bootstrap、首管理员存在、AI-PM 的服务身份与用户账号已由管理员配置。

**AI-PM 的服务身份由部署配置下发，不由 AI-PM 自助创建**：部署时在 token-service 的 JSON seed 文件中加入 `ai-pm` 与其强随机 secret（[5.2.1](./05-service-authentication.md#521-部署期服务身份json-文件注入推荐途径)），平台初始化后由管理员配置 ai-pm 所需的 audience grants（如 `ai-pm → file-service`）；AI-PM 部署侧只保管自己的 secret 并用它交换 service-jwt。

推荐分层：

```text
AI-PM Web UI
   |
AI-PM Backend / BFF
   |-- user context from LMMS IAM
   |-- AI-PM project/task authorization (AI-PM owns)
   |-- LMMS service identity for internal APIs
   |-- file-service object operations
   |-- notification-service announcement / unread / WS
   |-- audit-service queries where authorized
   |
LMMS API Gateway + internal service network
```

## 11.2 UI 能力映射

| AI-PM UI 区域 | LMMS 能力 | 建议边界 |
|---|---|---|
| 登录/个人设置 | IAM login、refresh、logout、sessions、password | LMMS 管理认证；AI-PM 管理自己的个人偏好 |
| 用户管理 | IAM 用户 API | 用户/租户基础信息由 IAM 管；AI-PM 项目成员关系仍由 AI-PM 管 |
| 角色/权限管理 | IAM RBAC、permission codes | 平台级角色由 IAM 管；项目内角色/资源授权由 AI-PM 管 |
| 租户管理 | IAM tenant | tenant identity 与隔离；项目归属和项目数据由 AI-PM 管 |
| 文件列表/附件 | File Object API | AI-PM 保存 file_id 与业务引用；文件权限通过 AI-PM 后端检查 |
| 通知中心 | Announcement + unread count + WebSocket | 公告可直接集成；任务/审批/Agent 消息需 AI-PM 自己建模 |
| 审计页面 | Audit API | 展示 LMMS 审计事件；AI-PM 自身业务审计由 AI-PM 记录 |
| 服务凭证管理 | Token bootstrap / audience grants | 仅平台运维/安全管理员可见，不能暴露普通项目成员 |

## 11.3 用户与租户映射

建议 AI-PM 在自己的数据库中保存 LMMS user ID 和 tenant ID 的外部引用，不复制密码、refresh token 或 IAM 内部凭证。

- 登录由 LMMS 完成；AI-PM 后端验证用户身份上下文。
- AI-PM 仍要判断用户是否属于某项目、是否能读取某需求或审批某变更。
- tenant_id 必须来自已认证身份/可信上下文；不能由浏览器任意指定。
- 如果 AI-PM 支持项目成员角色，应作为 AI-PM 领域权限管理，不要全部塞入全局 IAM role。

## 11.4 文件与 AI-PM 业务实体关联

推荐 AI-PM 数据库保存独立关联记录，例如：

```text
ai_pm_attachment
  id
  tenant_id
  project_id
  owner_user_id
  lmms_file_id
  purpose
  created_at
```

这只是 AI-PM 侧的建议模型，不是 LMMS 已有表或 API。上传/下载/删除必须经过 AI-PM backend：

1. 校验用户对项目/任务/需求的访问权限。
2. 使用 AI-PM backend 的 service identity 调 file-service。
3. 将 LMMS file ID 关联到 AI-PM 业务实体。
4. 下载时再次校验实体权限，再创建短时 presigned URL 或代理下载。
5. 删除时先处理 AI-PM 引用与业务审计，再调用文件服务删除。

**不要**让浏览器持有 file-service service-jwt，也不要将 storage_path 暴露给 UI。

## 11.5 通知中心的边界

AI-PM 可把 LMMS 公告放入通知中心的“平台公告”区域，显示公告详情、未读数和实时更新。

AI-PM 以下消息应由自身领域实现，除非 LMMS 后续提供明确消息 API：
- 任务分配、任务状态变化。
- 需求评审和审批待办。
- Agent 运行状态、失败升级、人工介入请求。
- 项目评论、提及、文件处理完成。
- 个人消息偏好和通知投递记录。

可以在 AI-PM 自己的通知聚合层把 LMMS 公告和 AI-PM 消息统一呈现，但需要保留来源、权限、已读语义和各自的操作接口；不要把 LMMS 公告 read API 用来标记 AI-PM 任务已读。

## 11.6 三层独立授权边界（严禁合并替代）

AI-PM 与 LMMS 集成必须保持以下 **三层严格独立** 的授权边界，任何一层都不得替代另一层：

1. **L1 — LMMS 平台级授权**：由 LMMS IAM 负责用户身份（`sub`）、Tenant 隔离（`tid`）、平台/租户角色及 `contracts/permissions.yaml` 定义的 57 个平台基座权限码（`IAM_*`、`TOKEN_*`、`FILE_*`、`AUD_*`、`NTF_*`、`CFG_*`、`SYS_*`）。**LMMS 与上层业务解耦，不内置任何 `PM_*` 业务权限码**——上层新增业务无需修改或重编 LMMS。
2. **L2 — AI-PM 项目级与工具级授权**：由 AI-PM 后端自行维护并校验团队成员、项目成员关系、项目角色、项目/需求/任务/文档/附件资源访问以及 `/mcp` 客户端设备凭据（`cpk_`）工具权限。
3. **L3 — AI-PM 业务审批**：需求正式确认、设计方案批准、发布放行及其他必须由人类显式作出的业务决策；**平台级权限（L1）与项目成员角色（L2）均不可跳过或替代 L3 人类业务审批**。

补充守则：
- 前端仅用于展示权限态，AI-PM 后端每次请求都必须重新校验 L1 + L2（以及触发审批门禁时的 L3）。
- Agent / 自动化任务严禁继承人类用户的无限权限，须由 AI-PM 明确界定 actor、审批门槛与最小操作范围。
- **管理面与审计隔离配置**：
  - `token-service` 内部管理面通过独立 fail-closed 白名单控制（`TOKEN_SERVICE_JWT_GRANT_ADMINS`、`TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS`、`TOKEN_SERVICE_KEY_ADMINS`、`TOKEN_SERVICE_OAUTH_CLIENT_ADMINS`，空即 403），普通业务服务（含 `ai-pm`）不应加入管理白名单。
  - `audit-service` 已实施 `tenant_id` 隔离与 `AUD_LOG_READ` / `AUD_LOG_EXPORT` RBAC 校验，且全局保留策略写入仅限 `platform_admin`（`tenant_id == 1 && ct`）。

### 11.6.1 6 个 Rust SDK 选型与 Token 边界

| SDK Crate | 目标入口与典型用途 | 凭证 / Token 类型 | 注意事项 |
| --- | --- | --- | --- |
| `idevance_http_client` | 共享 HTTP 传输、错误码分类、client_credentials 缓存 | 按调用方传入或 client_credentials | 默认 `token_endpoint` 为 `/tokens/access`；仅 GET 默认重试 |
| `idevance_iam_sdk` | 登录/刷新/登出、用户与角色权限查询（`/v1/iam/...`） | 用户访问 JWT（`aud=coder-micro-services`, `scope=access`） | 支持 `login_with_tenant`；`refresh()` 自动刷新内置动态 Bearer |
| `idevance_token_sdk` | OAuth 令牌交换、服务间 JWT 换取（`mint_service_jwt`）、API Key & Grant 管理 | `/tokens/service-jwt` 用 Bootstrap Token；`/api-keys` & `/admin/*` 用 `service-jwt (aud=token-service)` | 切勿将用户登录 JWT 传给内部 `service-jwt` 端点 |
| `idevance_file_sdk` | 附件上传/下载/删除/预签名（`/file/...`） | 内部 `service-jwt (aud=file-service)`（需先授 `ai-pm → file-service` grant） | `FileInfo.tenant_id` 为 `i64`；下载优先解析 RFC 5987 `filename*=`；不得向浏览器暴露 service-jwt |
| `idevance_notification_sdk` | 公告列表/详情/创建/发布/撤销/未读数/`mark_read`/`mark_all_read`（`/v1/notification/...`） | 用户访问 JWT（`aud=coder-micro-services`） | WS 实时推送按 `(tenant_id, user_id)` 隔离，断线由 REST 补齐 |
| `idevance_audit_sdk` | 操作日志/登录日志查询与保留策略管理（`/v1/audit/...`） | 用户访问 JWT + `AUD_LOG_READ` / `AUD_LOG_EXPORT`（保留策略写仅限 `platform_admin`） | 分页 `page` 从 `1` 起 |

### 11.6.2 鉴权失败与错误码处理约定

- **`401 Unauthorized`**：Access Token 过期、签名/受众不匹配、已被撤销或 `perm_epoch` 失效 → 尝试单飞 `refresh` 换新令牌；若 `refresh` 同样返回 `401`（或检测到重放），立即清空本地会话并引导重新登录。
- **`403 Forbidden`**：身份有效但缺少对应权限码、跨租户越权或未在服务 allowlist 中 → **不要重试刷新**，直接向调用方/UI 反馈无权限。
- **`404 Not Found`**：资源不存在或跨租户防枚举拒绝 → 统一按资源不可见处理，不泄露其他租户资源是否存在。
- **错误体解析**：LMMS 统一返回 `idevance_common_error` 结构 `{ "code": "<ERROR_CODE>", "message": "...", "request_id": "..." }`，后端日志必须保留 `code` 与 `request_id` 便于跨服务排障。

## 11.7 建议的集成顺序

0. **平台就绪前提**：部署运维已完成 Bootstrap 初始化（首管理员存在，见 [3.7](./03-user-authentication.md#37-bootstrap全新部署初始化首管理员)）；AI-PM 不执行、也不自动触发该步骤。

**0a. AI-PM 服务身份接入操作清单**（部署运维执行，一次完成）：

1. 在 token-service 的 JSON seed 文件中追加 `{"owner": "ai-pm", "token": "<强随机 secret>"}`，重启 token-service（文件机制见 [5.2.1](./05-service-authentication.md#521-部署期服务身份json-文件注入推荐途径)）。
2. 把该 secret 下发给 AI-PM backend 的部署配置（不进前端、不进 Git）。
3. 首管理员在管理面为 `ai-pm` 配置 audience grants（按需最小授权，如 `ai-pm → file-service`，见 [5.2](./05-service-authentication.md#52-bootstrap-与服务身份)）。
4. AI-PM backend 用 secret 交换 `aud=file-service` 的 service-jwt 并做一次最小调用验证。

1. 接入 IAM 登录、refresh、logout 和当前用户上下文。
2. 建立 tenant/user 外部 ID 映射和 AI-PM 项目级授权。
3. 配置 AI-PM backend 服务身份，验证 audience 最小授权。
4. 接入文件对象上传/下载，建立 file_id 关联。
5. 接入公告、未读数和 WebSocket 推送。
6. 接入审计查询；AI-PM 自己的审批/Agent 操作同时写自己的业务审计。
7. 做跨租户、无权限、服务凭证泄露、预签名 URL 过期、通知重连等负向测试。

## 11.8 需单独立项的 LMMS 能力

若 AI-PM 希望 LMMS 原生提供以下能力，需要先定义 API、权限、数据模型和事件契约，再实现：

- 通用个人站内信、任务通知和审批待办。
- 用户偏好、通知渠道、投递状态、邮件/短信。
- 文件夹、文件移动/复制、版本、回收站、预览和扫描。
- AI-PM 专用的项目/任务权限域（若决定由 LMMS 统一承载）。
- 完整的用户级文件授权 API（当前文件服务采用服务间调用模型）。

## 11.9 AI-PM 接入验收清单

- [ ] 用户登录、refresh、logout、session revoke。
- [ ] 不同租户之间用户、项目和文件不可越权访问。
- [ ] 前端无法直接调用内部 file-service。
- [ ] service-jwt 只授予需要的 audience，且不出现在浏览器。
- [ ] 文件下载每次经过 AI-PM 业务授权。
- [ ] 预签名 URL 使用短 TTL，不写日志。
- [ ] 公告已读和 AI-PM 任务已读分别存储。
- [ ] WebSocket 断线后通过 REST 补齐数据。
- [ ] AI-PM 自己的审批/Agent/项目操作有独立审计记录。
