# token-service 服务规范

## 必需组件

- [x] Dockerfile
- [x] AGENTS.md
- [x] README.md
- [x] tests/ 目录
- [x] /health 端点
- [x] /metrics 端点
- [x] migrations/ 目录
- [x] Swagger 配置（SWAGGER_ENABLED 开关）

## 环境变量

配置加载为手写 env overlay（`src/config.rs`，`TOKEN_` 前缀，仓库自带 `config/config.yaml` 作默认）。由 `validate_all_fields_present` 逐字段校验，任一 deployment-critical 字段为空即启动失败。

**必需字段（env 或 yaml 至少提供一份，否则 fail fast）：**

| 变量 | yaml 键 | 说明 |
|------|---------|------|
| TOKEN_DATABASE_URL | database.url | 数据库连接串（`mysql://` 或 `postgres://`，按 URL 前缀判方言） |
| TOKEN_JWT_PRIVATE_KEY_PATH | jwt_private_key_path | RS256 私钥文件路径 |
| TOKEN_JWT_PUBLIC_KEY_PATH | jwt_public_key_path | RS256 公钥文件路径 |
| TOKEN_ISSUER | issuer | JWT `iss` claim |
| TOKEN_USER_SERVICE_URL | user_service_url | iam-service 地址 |

**可选字段（有非敏感 `Default`）：**

| 变量 | 默认值 | 说明 |
|------|--------|------|
| TOKEN_SERVER_HOST | 0.0.0.0 | 监听主机 |
| TOKEN_SERVER_PORT | 4000 | 监听端口（compose 里显式设 8082） |
| TOKEN_DATABASE_MAX_CONNECTIONS | 16 | 连接池上限 |
| TOKEN_DATABASE_DB_TYPE | mysql | 目前仅支持 mysql |
| TOKEN_CONSUL_ADDR | http://localhost:8500 | Consul 地址（服务进程自注册 Consul，registrator sidecar 已于 2026-11-05 退役） |
| TOKEN_CONSUL_SERVICE_NAME | token-service | Consul 服务名 |
| TOKEN_CONSUL_SERVICE_ID_FILE | /tmp/token-service-id | Consul service id 文件 |
| TOKEN_JWT_KEYSTORE_PATH | jwt_keystore_path | 密钥库 JSON 路径；空 = 与 jwt_private_key_path 同目录的 `keystore.json`（2026-11-23 起为 JWT 签名密钥单一真相源） |
| TOKEN_JWT_MIN_RETENTION_SEC | 2592000 | 密钥 retired 后最短保留秒数（默认 30 天 = refresh TTL），到期才允许物理删除 |
| TOKEN_DEFAULT_ACCESS_TTL_SEC | 3600 | access token 默认 TTL |
| TOKEN_DEFAULT_REFRESH_TTL_SEC | 2592000 | refresh token 默认 TTL |
| TOKEN_DEFAULT_RESOURCE_TTL_SEC | 300 | resource token 默认 TTL |
| SWAGGER_ENABLED | true | 是否挂 SwaggerUi |
| RUST_LOG | info | 日志级别 |
| SERVICE_BOOTSTRAP_FILE | 空 | 服务身份 JSON seed 文件路径：`{"services":[{"owner","token"}]}`。文件缺失时自动生成（随机 40 位 secret）。seed 落库的是 **SHA-256 摘要**（V008 起），明文只在 seed/create/rotate 响应里出现一次。WP-LMMS-CONSUMER-BOOTSTRAP-FIX1 |
| SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT | false | `true` 时显式允许 `SERVICE_BOOTSTRAP_FILE` 未设置时回退到内置 dev 默认值（`DEFAULT_DEV_BOOTSTRAP`）。**FIX1 起默认 false = fail-closed**：未设置 FILE 且未 opt-in → 拒绝启动。仅 dev 栈显式启用 |
| （已下线）SERVICE_BOOTSTRAP_TOKENS / SERVICE_BOOTSTRAP_OWNERS | — | PR#30 起不再读取。**FIX1 起检测到非空值即拒绝启动**并给出迁移指引（CSV 对 1:1 迁入 JSON seed 文件） |
| TOKEN_SERVICE_JWT_GRANT_ADMINS | 空 | 可调用 `/admin/service-jwt-grants*` 管理面的 **service-jwt 主体清单**（canonical bootstrap owner，逗号分隔，`#old` 归一）。**空 = fail-closed**：任何 service-jwt 调管理面都 403（Web UI 的 user-jwt + 权限码入口不受影响）。WP-LMMS-SERVICE-JWT-AUDIENCE-ADMIN-02 P1-01 |
| TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS | 空 | 可调用 `/admin/bootstrap-tokens*` 管理面的 **service-jwt 主体清单**（canonical bootstrap owner，逗号分隔，`#old` 归一）。与 grant 清单**完全独立**、互不回退。**空 = fail-closed**：任何 service-jwt 调管理面都 403（Web UI 的 user-jwt + 权限码入口不受影响）。WP-LMMS-SERVICE-AUTH-FIX1 |

## 端点域

| 端点 | 方法 | 说明 |
|------|------|------|
| /tokens/access | POST | 签发 access_token（authorization_code 签发 access+refresh；client_credentials 只签 access、不签 refresh，RFC 6749 §4.4.3。**2026-11-05 P0-2：iam 不可达时两条授权流均 fail-closed**——authorization_code 签发空 permissions（不再兜底 admin 角色），client_credentials 同；对 iam 的 claims 调用改持自签 service-jwt `aud=iam-service`） |
| /tokens/refresh | POST | 刷新 token（refresh_token 单次使用，防重放） |
| /tokens/revoke | POST | 撤销 token（写 `token_revoked_jtis` DB 表；网关经 Redis 缓存做黑名单查询，本服务不直连 Redis） |
| /tokens/resource | POST | 签发受限资源令牌（自定义 TTL 与 scope；service-jwt `aud=token-service` 准入——2026-11-26 WP-LMMS-HARDEN-01-R1 收紧，修复公开签名神谕） |
| /tokens/user-jwt | POST | 签发用户身份 JWT |
| /tokens/service-jwt | POST | 签发 1h 服务间 JWT（bootstrap token 准入 + owner→audience grant 检查（WP-02）：无 active grant → 403 默认拒绝，DB 异常 → 500 fail-closed；canonical owner 含宽限期 `#old` 归一；系统授权 code-owned（`SYSTEM_GRANTS`，启动 seed + P0 校验），管理面（ADMIN-01）可查不可改删 system_managed 行） |
| /tokens/.well-known/jwks.json | GET | JWKS 公钥（active + retiring 全部密钥，各自 kid，RS256） |
| /.well-known/jwks.json | GET | JWKS 别名 |
| /api-keys | POST / GET | API Key 创建 / 列表（service-jwt `aud=token-service` 准入） |
| /admin/oauth-clients | POST / GET | OAuth 客户端创建（响应中一次性返回明文 client_secret；service-jwt 准入） |
| /admin/oauth-clients/{client_id} | PUT / DELETE | 更新 / 删除（service-jwt 准入） |
| /admin/oauth-clients/{client_id}/reset-secret | POST | 重置并返回新明文 client_secret（service-jwt 准入） |
| /admin/bootstrap-tokens | POST / GET | bootstrap token 新建（返回明文一次）/ 列表（**不含明文**；service-jwt 准入 + **Bootstrap Token 管理员清单** `TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS`，非清单主体 403） |
| /admin/bootstrap-tokens/{owner} | GET / DELETE | 查单条元数据 / 删除（service-jwt 准入 + Bootstrap Token 管理员清单） |
| /admin/bootstrap-tokens/{owner}/rotate | POST | 换新 token（返回明文一次；`?grace_period_sec=N` 给旧 token 留宽限期；service-jwt 准入 + Bootstrap Token 管理员清单） |
| /admin/bootstrap-tokens/{owner}/status | PUT | 启用 / 禁用（service-jwt 准入 + Bootstrap Token 管理员清单） |
| /v1/admin/bootstrap-tokens | POST / GET | **Web UI 用**：新建 / 列表（user-jwt + 权限码 `TOKEN_BOOTSTRAP_CREATE` / `_READ`） |
| /v1/admin/bootstrap-tokens/{owner} | GET / DELETE | Web UI 用：查单条 / 删除（权限码 `_READ` / `_DELETE`） |
| /v1/admin/bootstrap-tokens/{owner}/rotate | POST | Web UI 用：换新 token（body `{"grace_period_sec":N}`，权限码 `_UPDATE`） |
| /v1/admin/bootstrap-tokens/{owner}/status | PUT | Web UI 用：启用 / 禁用（body `{"status":"active\|disabled"}`，权限码 `_UPDATE`） |
| /admin/service-jwt-grants | POST / GET | audience grant 新建（重复 409）/ 分页查询（owner/audience/status 过滤；service-jwt 准入 + **grant 管理员清单** `TOKEN_SERVICE_JWT_GRANT_ADMINS`，非清单主体 403） |
| /admin/service-jwt-grants/{owner}/{audience} | GET / DELETE | 查单条 / 删除（system_managed 行 409；service-jwt 准入 + grant 管理员清单） |
| /admin/service-jwt-grants/{owner}/{audience}/status | PUT | 启用 / 禁用（`{"status":"active\|disabled"}`；service-jwt 准入 + grant 管理员清单） |

> WP-LMMS-SERVICE-JWT-AUDIENCE-ADMIN-02 (P1-01/P1-02)：service 入口不再仅凭
> `aud=token-service` 放行——JWT `sub`（canonical bootstrap owner）必须命中
> env `TOKEN_SERVICE_JWT_GRANT_ADMINS` / yaml `service_jwt_grant_admins`
>（逗号分隔，**空 = fail-closed 全拒**）。所有变更操作与 success 审计
> **同事务提交**（`DbPool::begin` + `db_tx_*!`）：审计失败 → 业务回滚 → 500。
>
> WP-LMMS-SERVICE-AUTH-FIX1：`/admin/bootstrap-tokens*`（service 入口）同款
> 两层防线——JWT `sub` 必须命中 env `TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS` /
> yaml `service_jwt_bootstrap_token_admins`（**独立清单，空 = fail-closed**，
> 不复用 grant 清单）。变更与 success 审计同事务落
> `token_bootstrap_token_audit`（V007），审计不含任何凭据材料。
| /v1/admin/service-jwt-grants | POST / GET | **Web UI 用**：新建 / 分页查询（user-jwt + 权限码 `TOKEN_SERVICE_JWT_GRANT_*`） |
| /v1/admin/service-jwt-grants/{owner}/{audience} | GET / DELETE | Web UI 用：查单条 / 删除（system_managed 行 409） |
| /v1/admin/service-jwt-grants/{owner}/{audience}/status | PUT | Web UI 用：启用 / 禁用（权限码 `_UPDATE`） |
| /admin/keys | GET | JWT 签名密钥列表（kid/status/时间戳，**不含密钥材料**，service-jwt 准入） |
| /admin/keys/rotate | POST | 轮换签名密钥：新钥签发、旧钥转 retiring（仍在 JWKS，旧 token 继续可验证，无人掉线）。body 可选 `{"expect_active_kid": "..."}` 防双轮换竞态（不匹配 409） |
| /admin/keys/{kid}/retire | POST | retiring → retired（移出 JWKS；仅 retiring 状态可退役，service-jwt 准入） |
| /admin/keys/{kid} | DELETE | 删除 retired 密钥；须超过 `TOKEN_JWT_MIN_RETENTION_SEC` 保留期，否则 409（service-jwt 准入） |
| /health | GET | 健康检查 |
| /metrics | GET | Prometheus 指标 |
| /swagger-ui | GET | OpenAPI UI（仅 SWAGGER_ENABLED=true 时暴露） |

## 内部端点 /token/internal/*

| 端点 | 方法 | 说明 |
|------|------|------|
| /token/internal/migrations/state | GET | schema 状态查询（Phase 10 G3）|

- 返回 1 个 V001 migration 的 marker-table 探测结果
- 鉴权：service-jwt `aud=token-service`（Phase 10 G3 service-jwt 扩面）
- 详见 `docs-site/guides/migrations-state.md`

## 豁免

（无）

## 表命名约定

所有表必须以 `token_` 前缀（MySQL/PostgreSQL 共享 `superpowers` 数据库）。详见 `contracts/db-conventions.md`，CI 网关：`node scripts/check-db-naming.js`。

## JWT 签名密钥生命周期（2026-11-23 起）

签名密钥单一真相源是 `keystore.json`（默认 `/app/keys/keystore.json`，compose 已挂
`token-keys` named volume）。要点：

- **fail-closed**：keystore 存在但损坏（JSON/PEM/公私钥不匹配/权限过宽）→ 拒绝启动，
  绝不静默重生成覆盖。旧 PEM 对存在时一次性导入（kid 保留 `"default"`，旧 token 不掉线）。
- **kid**：新钥 = SHA-256(公钥 DER) 前 16 字节 hex；导入旧钥 = `"default"`。
- **状态机**：active（签发）→ rotate → retiring（仅验证，仍在 JWKS）→ retire → retired
  （不在 JWKS）→ 超过 `TOKEN_JWT_MIN_RETENTION_SEC` 才可 DELETE。
- **原子写 + 权限**：`.tmp`+fsync+rename；文件 0600 / 目录 0700（unix 加载时校验）。
- 管理端点 `/admin/keys*`（service-jwt `aud=token-service`）；离线工具 `keytool`
  （inspect/rotate/retire/delete/backup/restore，容器内 `/app/keytool`）。
- 备份/恢复/轮换操作手册见 README「JWT 签名密钥」章节。
- 设计与 fail-closed 矩阵：`docs/superpowers/specs/2026-11-23-token-jwt-key-persistence-design.md`。

## Bootstrap token 存储（2026-11-09 起）

`POST /tokens/service-jwt` 的准入凭据持久化在 `token_bootstrap_tokens` 表（V003 迁移）：

| 列 | 说明 |
|---|---|
| `owner` | 主键。服务名（`iam-service` 等），JWT 的 `sub` 即此值 |
| `token_hash` | **SHA-256 hex 摘要**（WP-LMMS-CONSUMER-BOOTSTRAP-FIX1 / V008 迁移起；V008 把存量明文行就地转换，认证侧保留 pre-V008 明文行兜底读）。数据库不存明文 token |
| `status` | `active` / `disabled`；非 active 一律拒绝 |
| `expires_at` | 可空。NULL = 永久；非空且已过期则拒绝 |
| `last_used_at` | 最近命中时间（预留给运维审计） |

启动时自动 seed（`models/bootstrap_token.rs::seed_bootstrap_tokens`）：

- **来源优先级（WP-LMMS-CONSUMER-BOOTSTRAP-FIX1 起）**：`SERVICE_BOOTSTRAP_FILE`（JSON 文件；缺失自动生成随机 secret）→ 内置 dev 默认值（**仅当** `SERVICE_BOOTSTRAP_ALLOW_DEV_DEFAULT=true` 显式 opt-in）。
- **fail-closed**：FILE 未设置且未 opt-in → **拒绝启动**；非法 JSON / 空 services / owner 重复或字符非法 / token 为空 → **拒绝启动**（`sqlx::Error::Protocol`）。旧 CSV env 非空且 FILE 未设置 → 拒绝启动并给出迁移指引。绝不静默回退到硬编码 dev token。
- **语义**：按 `owner` 补插——表里没有该 owner 才 INSERT，已有的行不动。因此幂等（重复启动不重复插），也不会覆盖运维已 rotate 过的 token。
- 新增服务时的完整步骤见 `docs-site/guides/service-to-service-auth.md`「新增一个服务时怎么加 token」。

## AI 检查时机

修改 services/token-service/ 下文件时自动检查
