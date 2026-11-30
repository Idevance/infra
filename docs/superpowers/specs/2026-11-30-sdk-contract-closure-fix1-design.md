# WP-LMMS-SDK-CONTRACT-CLOSURE-FIX1 设计说明

日期：2026-11-30
分支：`fix/wp-lmms-sdk-contract-closure-fix1`（基于 github/main `f691d585`）
范围：IAM / Audit / Notification 三个 Rust SDK + Java notification SDK 契约闭环。
排除：File SDK、Token SDK（各自工作项负责）。

## 权威依据

- 服务端 Router/Handler/DTO：`services/{iam,audit,notification}-service/src`（代码优先于 yaml）。
- 网关路由表：`examples/docker-deploy*/config/api-gateway/routes/*.router.toml` ——
  98 条 upstream 中 96 条业务路由全部 `/v1/<svc>/...` 前缀（仅 `/.well-known` 例外），
  api-gateway 是唯一公共入口（根 AGENTS.md / docs/platform-user-guide 全部 curl 示例带 `/v1`）。
- Java SDK（同平台 SDK 家族）path 全部带 `/v1`，与路由表一致。

## 差异表与修复依据

### 全局（三个 Rust SDK）

| # | 差异 | 服务端真相 | SDK 现状 | 修复 | 依据 |
|---|---|---|---|---|---|
| G1 | 路径前缀缺 `/v1` | 网关仅暴露 `/v1/<svc>/...` | `{base}/iam/...` 等 | 全部 URL 加 `/v1/` | router.toml 96/96；Java SDK 对照；平台指南示例 |
| G2 | 404/409 落 `SdkError::Network` | 服务端常见 404（get/update 未命中、revoke 未投递）与 409（create 冲突） | `_ => Network` | `KudiHttpError` 新增 `NotFound`/`Conflict` 变体，ensure_success 映射 | 错误响应处理为任务检查项；仓库内无外部穷尽 match，零破坏 |

### Rust IAM SDK

| # | 差异 | 服务端真相（routes/users.rs / roles.rs / dto/*） | SDK 现状 | 修复 |
|---|---|---|---|---|
| I1 | update_user method | `PUT /iam/users/{user_id}`（无 POST） | POST | → PUT |
| I2 | update_role method | `PUT /iam/roles/{role_id}`（无 POST） | POST | → PUT |
| I3 | list_permissions 缺必填分页 | `PermissionQuery.page/size: u32` 无 default（必填），另支持 keyword/category | 不带 query → 服务端 400 | 新增 `ListPermissionsQuery`（keyword/category/page/size） |
| I4 | ListUsersQuery.dept_id 幻觉参数 | `UserQuery.org_unit_id`（无 dept_id，未知参数被忽略 → 过滤静默失效） | `dept_id` | 改名 `org_unit_id` |
| I5 | UserResponse.dept_id 幻觉字段 | `UserResponse` 无 dept_id | `dept_id: Option<String>` 恒 None | 删除；补 `email_verified/phone_verified: bool`（serde default）、`last_login_at/last_login_ip: Option` |
| I6 | RoleResponse.data_scope 类型 | 服务端响应 `data_scope: String` | `i32` → 解析必炸 | → `String`（请求侧 `CreateRoleRequest.data_scope: i32` 服务端确为 i32，保持） |
| I7 | PermissionResponse.category 类型 | 服务端响应 `category: String` | `i32` → 解析必炸 | → `String` |
| I8 | CreateUserRequest 不对齐 | `password: Option<String>`、`role_ids: Option<Vec<String>>`、`send_invitation: Option<bool>`；无 tenant_slug | `password: String` 必填；含 tenant_slug；缺 role_ids/send_invitation | password → Option、删 tenant_slug、补 role_ids/send_invitation |
| I9 | RefreshResponse 缺 user | refresh 返回 `LoginResponse`（含 user: UserInfo） | 无 user 字段 | 补 `user: UserInfo` |
| I10 | ListRolesQuery 缺 status | `RoleQuery.status: Option<String>` | 缺 | 补 status builder |

### Rust Audit SDK

| # | 差异 | 服务端真相（routes/retention.rs） | SDK 现状 | 修复 |
|---|---|---|---|---|
| A1 | update_retention_policy method | `PUT /audit/retention/policy`（无 POST） | POST | → PUT |
| A2 | 其余（query 参数、LoginLog/OperationLog 字段、分页 envelope、cleanup 响应） | 一致 | — | 仅随 G1/G2 调整 |

### Rust Notification SDK

| # | 差异 | 服务端真相（rest.rs） | SDK 现状 | 修复 |
|---|---|---|---|---|
| N1 | create/publish/revoke 返回值 | 201 `{"id"}`；200 `{"id","status","user_count"}`；200 `{"id","status"}` | create 已闭环；publish/revoke 丢弃 body 返回 `()` | publish → `PublishResult{id,status,user_count}`；revoke → `RevokeResult{id,status}`（类型化，契约可测） |
| N2 | unread_count 返回 | `{"count": i64}` | `serde_json::Value` | → `UnreadCountResponse{count: i64}` |
| N3 | 其余（list/detail/query 参数、Announcement 字段含 read/expire_at） | 一致（PR #31 已修） | — | 仅随 G1/G2 调整 |

### Java notification SDK

| # | 差异 | 服务端真相 | SDK 现状 | 修复 |
|---|---|---|---|---|
| J1 | publishAnnouncement 返回 | `{id,status,user_count}` | `readValue(Announcement.class)` → 全 null 空壳（FAIL_ON_UNKNOWN_PROPERTIES=false 掩盖） | 新增 `PublishAnnouncementResult`，返回它 |
| J2 | createAnnouncement 返回 | 201 `{"id"}` | `readValue(Announcement.class)` → 只有 id 的空壳 | 返回 `long id`（`CreateAnnouncementResult` 简化为 long，创建调用方只需要 id） |
| J3 | AnnouncementRequest 字段 | `title/body/publish_at/expire_at/pinned/popover/recipients[{scope_type,scope_id}]` | `content/audience/level/channels/expiresAt`（服务端 400，端到端不可用） | 重写对齐，`@JsonProperty` snake_case |
| J4 | Announcement 字段 | 服务端 Announcement（title/body/publish_at/expire_at/pinned/popover/status/created_by/created_at/read） | `content/audience/level/creatorId/publishedAt/expiresAt/channels` 幻觉字段 | 重写对齐 |
| J5 | URL 前缀 / unread / markAsRead / PageResult | `/v1`、`{count}`、`POST /{id}/read`、`{items,total,page,size}` | 全部一致 | 不动 |

签名破坏说明：J1/J2/J3/J4 改 public API。下游仅业务仓（apps/pm，本仓外），现状
create/publish 端到端就是坏的（请求体缺必填字段 → 400；响应解析出空壳），修复是
唯一正确方向；项目处于开发阶段无生产数据（根 AGENTS.md），不做兼容层。

### 记录不修的差异（服务端/OpenAPI 层）

- `openapi.yaml(iam)` 缺 `PUT /iam/auth/password`（代码 routes/auth.rs:28 同 handler 挂了
  POST+PUT）。SDK 用 POST 合法，不受影响；yaml 漂移属服务端生成链路问题，不在本任务改。
- audit `routes/export.rs` 两个导出路由从未挂载（死代码，openapi 无此二者）→ 不给 SDK 加。
- iam `SessionInfo.is_current` 恒 false；`UserClaimsResponse` serde rename `tid/ct` ——
  均为 internal/service-jwt 端点，公开 SDK 不覆盖。

## 测试设计

- wiremock 真实 HTTP 契约测试（既有模式）：断言 method+path（含 /v1）、请求体 JSON
  形状、query 参数、响应 DTO 解析（用服务端真实字段，含 String 型 data_scope/category）、
  错误码映射（401/403/404/409/429/500）、分页 envelope。
- 新增重点用例：update 用 PUT（wiremock 无 PUT mock 即失败，天然防回归）、
  list_permissions 带 page/size、data_scope=String 解析、publish/revoke/unread
  结构化返回、CreateUserRequest 序列化形状（无 tenant_slug、含 role_ids）。
- Java：MockWebServer 契约测试（沿用 sdk/java 既有测试基建），验证请求体 JSON
  与响应解析；`mvn test`（本机 JDK21 + Maven）。

## 明确不做

- 不改 File/Token SDK；不改服务端行为与 DB schema；不改网关路由表；
  不给 SDK 加 internal/service-jwt 端点；不做 API 兼容层。
