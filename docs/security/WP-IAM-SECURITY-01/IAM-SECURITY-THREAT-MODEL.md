# WP-IAM-SECURITY-01 — IAM & Token Security Threat Model

- **基线 SHA**：`282ac96085a24df871bc7a0268e630644c2a6a1b`
- **建模方法**：基于信任边界（Trust Boundaries）+ STRIDE + 端到端复合攻击链（Attack Chains），结合实证源码缺陷。

---

## 1. 系统资产与信任边界

### 1.1 核心高价值资产

| 资产 | 说明 | 失陷后果 |
| --- | --- | --- |
| **RSA-2048 签名私钥（`token-service`）** | 签发全平台 `user-jwt`、`access_token`、`refresh_token`、`service-jwt` | 全平台任意身份伪造 |
| **`platform_admin` / `ct=true` 跨租户权柄** | `TenantScope::CrossTenant` 绕过全平台所有 `AND tenant_id = ?` SQL 过滤 | 跨租户全库读写与破坏 |
| **`iam_permissions` 全局权限字典** | 平台所有租户共享的权限码表 | 任意权限伪造或全站权限清空 DoS |
| **`token_service_jwt_grants` & `token_bootstrap_tokens`** | 服务间信任与 `service-jwt` 签发授权矩阵 | 集群内部横向渗透与任意服务冒充 |
| **用户会话（`iam_refresh_tokens` + Redis `blacklist`/`perm_epoch`）** | 长寿命刷新凭据与实时权限失效状态 | 账号持久化接管与权限回收失效 |

### 1.2 信任边界（Trust Boundaries）

```
[T0 不可信公网]
   │  HTTPS / HTTP
   ▼
[TB1: api-gateway :3000]  ── 唯一公网入口：JWT 验签 / 黑名单 / perm_epoch / 限流 / 路由白名单
   │  明文透传 Authorization: Bearer <jwt>（无 mTLS）
   ▼
[TB2: 内部微服务网段]
   ├── iam-service :8081        (RBAC / 租户 / 用户 / 会话 / 内部 claims)
   ├── token-service :8082      (RS256 签发 / 密钥管理 / OAuth / service-jwt / grants)
   ├── notification-service     (公告 / WS / 本地 membership 投影)
   ├── audit-service            (审计日志 / 保留策略)
   ├── file-service             (对象元数据 / 预签名)
   └── prue_backend             (动态路由 / 菜单配置)
   │
   ▼
[TB3: 共享数据与控制面]
   ├── MySQL / PostgreSQL       (共享库 + tenant_id 逻辑隔离)
   ├── Redis                    (blacklist:{jti}, perm_epoch:{uid})
   └── RabbitMQ                 (iam.permission.changed 等事件总线)
```

---

## 2. 端到端实证攻击链（Compound Attack Chains）

### 攻击链 AC-1：零凭据公网匿名 → 全平台接管（Critical）

**组合缺陷**：`IAM-P0-1` + `IAM-P0-2` + `IAM-P0-6`（或自写权限）+ `IAM-P1-1`

1. 匿名攻击者向公网网关发送 `POST /v1/iam/tenants`，绕过所有认证直接创建新租户 `T_evil` 与管理员 `U_evil`。
2. 攻击者以 `U_evil` 登录获取真实 RS256 签名 JWT。
3. 提权至 `platform_admin`（两条独立路径任选其一）：
   - **路径 3a**：`POST /v1/iam/roles` 在 `T_evil` 下创建 `code="platform_admin"`，调用 `PUT /v1/iam/users/{U_evil}/roles` 自绑后重登 → 拿到 `ct=true`。
   - **路径 3b**：`POST /v1/iam/users` 带 `role_ids=["role-platform-admin-seed"]` 创建用户并登录 → 拿到 `ct=true`。
4. 若需接管服务间凭据面：调用 `POST /v1/iam/permissions` 写入 `TOKEN_BOOTSTRAP_CREATE` / `TOKEN_SERVICE_JWT_GRANT_CREATE` → 绑给自身角色 → 重登 → 经网关调用 `/v1/admin/bootstrap-tokens` 与 `/v1/admin/service-jwt-grants`，铸造任意服务的 `service-jwt`。
5. 结果：**零前置凭据直接取得全平台跨租户读写权与服务间身份铸造权**。

### 攻击链 AC-2：单租户零权限普通员工 → 租户接管 & 全平台权限破坏（Critical）

**组合缺陷**：`IAM-P0-2` + `IAM-P0-1`

1. 任意租户内没有任何角色的普通用户登录获取 JWT。
2. 直接调用 `GET /v1/iam/roles` + `PUT /v1/iam/users/{self}/roles` 赋予自己 `tenant_admin`（或执行 AC-1 步骤 3 升为 `platform_admin`）。
3. 还可直接 `DELETE /v1/iam/permissions/{id}` 清空全平台所有租户对该权限的绑定并触发大面积 401。

### 攻击链 AC-3：被降权 / 被禁用用户持久化绕过撤销（Critical）

**组合缺陷**：`IAM-P0-4` + `IAM-P0-7` + `IAM-P0-8` + `IAM-P1-4`

1. 管理员禁用攻击者账号、禁用/删除其特权角色、或对其发起密码重置/Token 撤销：
   - 若调用 `/v1/tokens/revoke`：仅写 DB `token_revoked_jtis`，网关不查，**100% 无效**。
   - 若禁用用户或改密：不写 `perm_epoch`、不撤 `iam_refresh_tokens`，旧 Access Token 在 TTL 内继续有效。
   - 若降权角色写了 `perm_epoch`：攻击者只需用另一普通账号每 4.9 秒打一次受保护接口，将 Gateway `PermEpochCache[0]` 钉死为 `None`，**持续绕过 `perm_epoch` 校验**；即使触发重登，因 `IAM-P0-7`，禁用/已删角色的权限在重新登录后依然被签回新 JWT。
   - 若攻击者曾拿过 OAuth `refresh_token` 或 `access_token`：直接用 `access_token` 调 `POST /v1/tokens/refresh` 换出新长寿命 Refresh Token（`IAM-P0-5`），或直接用 Refresh Token 调业务 API。

### 攻击链 AC-4：单一受限内部服务失陷 → 平台密钥与用户身份全面接管（High）

**组合缺陷**：`IAM-P1-1` + `IAM-P1-2` + `IAM-P0-5`

1. 持有 `aud="token-service"` grant 的服务（如 `iam-service`）若被入侵，因 `/admin/keys*`、`/admin/oauth-clients*`、`/api-keys` 无调用方 `sub` allowlist，攻击者可直接轮换/删除全平台签名密钥（同时借 `IAM-P1-3` 使所有下游 1 小时大面积 401）或签发任意高权 API Key。
2. 持有任意其他 `aud`（如 `file-service`）的 `service-jwt` 若被窃取：由于 Gateway、IAM、Notification、Prue 用户面均不校验 `aud` 与 `purpose`，该 `service-jwt` 可直接跨受众访问上述服务；若申请时声明 `ct=true`（`service_jwt.rs` 未限制），还可直接通过 `prue_backend::require_menu_admin` 篡改前端路由或跨租户枚举 IAM 用户。

### 攻击链 AC-5：跨用户 / 跨租户会话定点踢出（Critical）

**组合缺陷**：`IAM-P0-3`

1. 任意租户登录用户获知任意受害者（含其他租户管理员）的 `session_id` 后，调用 `DELETE /v1/iam/auth/sessions/{session_id}`，因 `let _ = principal;` 与 SQL 仅 `WHERE id = ?`，跨租户强行撤销对方会话。

---

## 3. STRIDE 威胁映射与缓解对照

| STRIDE | 典型威胁 | 对应审计编号 | 目标控制措施（FIX 阶段） |
| --- | --- | --- | --- |
| **Spoofing（仿冒）** | Refresh/Service Token 冒充 User Access Token；Access Token 冒充 Refresh Token；跨受众使用 Service JWT | P0-5, P1-1 | 强制 `scope`/`purpose`/`aud`/`nbf` 校验；三类令牌严格隔离（FIX-C, FIX-E） |
| **Tampering（篡改）** | 非授权用户篡改角色/全局权限表/组织归属/OAuth 客户端/签名密钥 | P0-1, P0-2, P1-2 | 全量 RBAC 权限码门禁 + 保留角色保护 + 同租户引用校验 + Token Admin `sub` allowlist（FIX-A, FIX-E） |
| **Repudiation（抵赖）** | 撤销接口匿名可刷、改密/禁用未清会话导致无法界定越权窗口 | P0-8, P1-4 | 撤销端点鉴权 + 改密/禁用同步撤销全会话与刷 `perm_epoch` + 审计日志（FIX-C, FIX-D, FIX-E） |
| **Information Disclosure（信息泄露）** | `ct=true` 提权读全租户数据；`GET /iam/permissions*` 匿名读 | P0-1, P0-2 | 封闭匿名租户注册与 `platform_admin` 提权；补齐全端点认证授权（FIX-A） |
| **Denial of Service（拒绝服务）** | `PermEpochCache` Key-0 污染全站 401；密钥轮换后未知 `kid` 引发 1h 全站 401；全局删权限；跨用户踢会话；随机 `kid` 触发 JWKS 刷新风暴 | P0-3, P0-4, P1-3 | 无损字符串缓存键 + 会话归属绑定 + 带冷却/单飞的 JWKS 按需刷新 + `read().await`（FIX-B, FIX-E） |
| **Elevation of Privilege（权限提升）** | 匿名建租户→`platform_admin`；普通用户自授 `tenant_admin`；禁用/删除角色权限重登复活；契约校验空过引入污染 | P0-1, P0-2, P0-6, P0-7, P1-4 | 租户注册受控 + 租户权限白名单 + 70 码完整播种 + SQL 有效态全过滤 + `js-yaml` 强校验（FIX-A, FIX-D, FIX-E） |
