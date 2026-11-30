# WP-LMMS-SERVICE-AUTH-FIX1 — Bootstrap Token 管理权限闭环设计

日期：2026-11-30
分支：`fix/wp-lmms-service-auth-fix1`（基于 main `f691d585`）

## 1. 问题

`/admin/bootstrap-tokens*`（service-jwt 入口）只要求 `aud=token-service` 的
middleware 准入。`aud` 只证明"有权访问 token-service"，不证明"有权管理其他
服务的 Bootstrap Token"。而 Bootstrap Token 管理面可以创建 / rotate / 禁用 /
删除**任意服务**的服务身份凭据——能 rotate 就等于能冒充任意服务，属最高级
凭据管理能力，必须独立授权。

参照既有模式：grant 管理面（WP-LMMS-SERVICE-JWT-AUDIENCE-ADMIN-02 P1-01/
P1-02）的 `TOKEN_SERVICE_JWT_GRANT_ADMINS` 部署清单 + 双层检查 + 同事务审计。

## 2. 权限设计（两层）

- 第一层（不变）：`verify_aud_principal_middleware("token-service")` —
  service-jwt 验签 + audience 校验。
- 第二层（新增）：handler 内任何业务读写之前执行
  `require_bootstrap_token_admin(&state, &principal)`。

清单配置：

| 项 | 值 |
|---|---|
| env | `TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS`（逗号分隔） |
| yaml | `service_jwt_bootstrap_token_admins`（serde default 空） |
| 判定主体 | 验签后 service-jwt `sub`（`Principal.user_id`，客户端不可伪造） |
| 归一 | 双方 canonical（strip 宽限 `#old` 后缀），grace token 与正式 token 等价 |
| 空 / 缺失 / 解析失败 | fail-closed：全部 service-jwt 主体 403 |
| 与 grant 清单关系 | **完全独立**，不复用 `service_jwt_grant_admins` |
| 请求体 / URL 参数 | 仅是操作目标，不参与权限判定 |
| Web UI 入口 | user-jwt + 权限码模型不变（`/v1/admin/bootstrap-tokens*`） |

`TokenServerState` 新增：

- 字段 `service_jwt_bootstrap_token_admins: Arc<Vec<String>>`
- 方法 `is_service_jwt_bootstrap_token_admin(subject) -> bool`

## 3. 审计设计

现状：Bootstrap Token 管理操作**零审计**（grant 管理面已有
`token_service_jwt_grant_audit`，但表结构带 audience 列，不适用）。

新增 append-only 表 `token_bootstrap_token_audit`（V007，MySQL/PG 双方言）：

```
id, actor_id, actor_type, owner, action, before_status, after_status,
request_id, result, detail, occurred_at
```

- action：`create | rotate | enable | disable | delete | update`
  （`update` 仅用于权限拒绝时目标状态未知/非法的场景，与 grant 审计约定一致）；
- result：`success | denied`；
- request_id：`X-Request-Id`（严格 UUID 校验，非法回退服务端 UUID），
  复用 `service_jwt_grant_admin::request_id_from_headers`；
- actor：service 入口 = `Actor::Service{subject}`（JWT sub），web 入口 =
  `Actor::User{user_id}`（复用 `grant::Actor`）；
- **安全红线**：不记录 token 明文 / token_hash / Authorization header /
  JWT 全文；detail 是静态短文案，错误响应不带动态内容；
- **原子性**：变更类成功操作与 success 审计行**同一事务提交**
  （审计写失败 → 业务变更整体回滚 → 500）；denied / 404 无业务变更，
  审计 best-effort（失败只 log）；
- Web UI 入口同步落审计（actor 为 user），权限模型本身不变——
  这与 grant 管理面"双入口共用 ops + 双入口审计"的既有形态一致。

事务化改造（`models/bootstrap_token.rs`）：新增 `*_tx` 系列
（`find_by_owner_for_update` / `create_tx` / `rotate_tx` / `set_status_tx` /
`delete_tx`），池级旧函数保留（seed / 内部用途不变）。写路径统一
`FOR UPDATE` 行锁读 before → 判定（404 / 幂等）→ 条件写 → 同事务审计 →
COMMIT。`set_status` 顺带修掉 MySQL「值未变 affected=0 被误判 404」的
隐性问题（幂等命中直接返回当前行，不产生变更与审计）。

## 4. 迁移

`V007__bootstrap_token_audit.sql`（双方言）：纯 `CREATE TABLE IF NOT EXISTS`
幂等脚本 + 哨兵表 `token_migration_v007_applied`，无 rust_step。
Forward-only，不改动既有迁移。

## 5. 测试

`tests/bootstrap_token_admin_test.rs`（MySQL 共享容器，真库）扩容：

- 身份认证：无 Bearer 401 / 错 audience 401 / 清单外主体 403；
- 权限控制：普通服务身份（`payment-service`）对 6 个端点全部 403；
- 管理员：`ops-service` 在清单 → 全操作可执行；改 URL owner / 请求体 owner
  无法越权；`ops-service#old` 与 `ops-service` canonical 等价；
- fail-closed：空清单全 403；配置空项解析后不放行；
- 数据完整性：403 请求后行集不变、无新凭据、无 rotate、状态不变、无删除；
  denied 审计落行且不含凭据材料；
- 审计：success 行与业务变更同事务（无法构造"变更成功但无审计"）。

`tests/bootstrap_token_admin_pg_test.rs`（新增，PG 真库，`TEST_PG_URL` 外部
容器模式，缺变量自动 skip）：核心矩阵在 PG 方言复验（认证 / 403 / 管理员
全流程 / fail-closed / 审计落行 / denied 无副作用）。

## 6. 部署

- env 清单进 `services/token-service/AGENTS.md` 与 README；
- 两个部署单元 compose 的 token-service `environment:` 增加
  `TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS: "${TOKEN_SERVICE_BOOTSTRAP_TOKEN_ADMINS:-}"`
  （默认空 = fail-closed，部署方显式赋值才放权）；
- openapi.yaml 重新生成（新增 403 响应文档）。

## 7. 明确不做

- 不改 Service JWT claims 契约 / grant 管理权限 / Web UI 权限模型；
- 不改 Bootstrap Token 表 schema（审计是新表）；
- 不引入 RBAC 框架 / 通用审计事件平台 / 中间件抽象；
- 不动 IAM / Notification / File Service。
