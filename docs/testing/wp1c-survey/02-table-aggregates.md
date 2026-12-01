# P0-2 业务表清单与聚合边界

**状态：SURVEY DRAFT（P0 只读调查产物）**
**核对基线：** research/wp1c-03-stage-a-oauth-client-assessment HEAD（= github/main `bd5722f8` + docs）
**调查日期：** 2026-12-02
**方法：** 从 `services/*/migrations/mysql/*.sql` 提取全部 CREATE TABLE（排除 `*_migration_vNNN_applied` 哨兵表）；阅读查询代码按「同模块/同事务共读共写」归组候选 Store 聚合。

## 1. 表清单（按服务，共 36 张业务表）

| 服务 | 表（迁移来源） | 数量 |
|---|---|---:|
| token-service | token_oauth_clients(V001)、token_auth_codes(V001)、token_revoked_jtis(V001)、token_refresh_markers(V001)、token_bootstrap_tokens(V003)、token_service_jwt_grants(V004)、token_service_jwt_grant_audit(V006)、token_bootstrap_token_audit(V007) | 8 |
| file-service | file_files(V001，V002/V003 改类型)、file_presign_urls(V001) | 2 |
| audit-service | audit_operation_logs、audit_login_logs、audit_api_access_logs、audit_events（全 V001） | 4 |
| iam-service | iam_users/roles/permissions/menus/org_units/user_roles/role_permissions/user_org_units/refresh_tokens/login_logs/outbox_events(V001)、iam_outbox_events_archive(V002)、iam_tenants(V003)、iam_one_time_tokens(V010)、iam_bootstrap_init_requests(V011，V012 加列) | 15 |
| notification-service | ntf_announcements/recipients/deliveries/read/templates/event_idempotency/ntf_outbox_events(V001，V002 加 tenant_id)、ntf_user_projection(V003) | 8 |
| prue_backend | prue_menu_configs(mysql/pg/sqlite V001 三方言表集一致) | 1 |

合计 38 张（含 2 张零引用孤儿表，见 §5）。src/db.rs 的动态 CREATE TABLE（file/iam/notification/token 四处 `marker_ddl`）只建迁移哨兵表，非业务表。

## 2. 聚合映射表：服务 → 候选 Store → 覆盖表

> 「跨表事务」列：✔ = 有多语句事务（切片绕行 P0-4 白名单）；✘ = 无。

| 服务 | 候选 Store 聚合 | 覆盖表 | 主要查询代码 | 跨表事务 | 既有范式 |
|---|---|---|---|---|---|
| token | TokenStore | token_revoked_jtis + token_refresh_markers + token_auth_codes | `store/mod.rs:50-74`、`store/mysql.rs:28-119`；入口 revoke/refresh/auth_code_svc | ✘ | ✔ WP-1C-01 |
| token | **OAuthClientStore** | token_oauth_clients | `service/oauth_client_svc.rs:91-320`；`routes/access.rs:102`、`main.rs:70`(seed) | ✘ | 评估毕（WP-1C-03 推荐） |
| token | BootstrapTokenStore 候选 | token_bootstrap_tokens + token_bootstrap_token_audit | `models/bootstrap_token.rs:472-864`；`routes/bootstrap_token_admin.rs:236-459` | ✔（主表+审计同事务，FOR UPDATE） | |
| token | ServiceJwtGrantStore 候选 | token_service_jwt_grants + token_service_jwt_grant_audit | `models/service_jwt_grant.rs:82-654`；`routes/service_jwt_grant_admin.rs:232-391`、`routes/internal_bootstrap.rs:177-215` | ✔（grant+audit 同事务，FOR UPDATE） | |
| file | FileMetadataStore | file_files | `store/mod.rs`、`store/sql.rs:68-101`；写 `services/file.rs:392-421` | ✘（上传靠补偿） | ✔ WP-1C-02 |
| file | PresignUrlStore 候选（或并入 FileStore） | file_presign_urls (+file_files 删除路径) | `services/file.rs:266-270,355-390,423-438` | ✘（跨两表顺序写，靠幂等重试） | |
| audit | OperationLogStore 候选 | audit_operation_logs | `services/audit.rs:39-71,121-248`(读)、`cleanup.rs:36-64,82-86`(COUNT/DELETE) | ✘ | |
| audit | LoginLogStore 候选 | audit_login_logs | `services/audit.rs:55-83,164-221`(读) | ✘（无应用内写路径） | |
| audit | EventStore 候选 | audit_events | `consumer.rs:35-44,128-155`(幂等 upsert) | ✘（单条 upsert） | |
| notification | AnnouncementStore 候选 | ntf_announcements + recipients + deliveries + reads | `db.rs:228-633,679-783`（db.rs 即事实 DAL） | ✔（publish tx2：deliveries+status+outbox） | |
| notification | WelcomeFlow 幂等写链 | ntf_event_idempotency + announcements + recipients + deliveries + ntf_outbox_events | `service/announcement_service.rs:93-249` | ✔（5 表/1 outbox 同事务） | |
| notification | ProjectionStore 候选 | ntf_user_projection | `db.rs:845-1225`（apply×3 / replace / resolve_users_by_scopes） | ✔（FOR UPDATE + upsert） | |
| notification | TemplateStore 候选 | ntf_templates | `service/announcement_service.rs:27-50` | ✘ | |
| notification | OutboxPublisher | ntf_outbox_events | `libs/common-event/src/outbox.rs:130`；`bin/outbox_publisher.rs:155` | 只随宿主事务 | |
| iam | UserStore 候选 | iam_users | `service/user_svc.rs:80-994`（34 处） | 多为单表 | |
| iam | SessionStore 候选 | iam_refresh_tokens + iam_login_logs | `service/auth_svc.rs:229,262,376,442-551`；撤销 `self_service.rs:217` | ✘（log 与 token 分开写） | |
| iam | RoleStore 候选 | iam_roles + iam_user_roles + iam_role_permissions | `service/role_svc.rs:37-737`；`tenant_svc.rs:36-211` | ✔（多表事务） | |
| iam | PermissionStore 候选 | iam_permissions (+iam_role_permissions) | `service/permission_svc.rs:41-414`；鉴权读 `auth_svc.rs:430-440` | 与 RoleStore 共享事务 | |
| iam | OrgStore 候选 | iam_org_units + iam_user_org_units | `service/org_svc.rs:37-585`（delete tx `:329-412`、assign tx `:439-501`） | ✔（两表同事务） | |
| iam | SelfServiceStore 候选 | iam_one_time_tokens + iam_users + iam_refresh_tokens | `service/self_service.rs:66,114,175,217` | ✘（顺序写） | |
| iam | TenantStore 候选 | iam_tenants | `tenant_svc.rs:20-211` | ✔（register 横跨六表） | |
| iam | BootstrapStore 候选 | iam_bootstrap_init_requests | `bootstrap/executor.rs:36-178`、`admin_steps.rs:220-563` | ✔（事务内建 users/roles/user_roles） | |
| iam | OutboxStore | iam_outbox_events (+archive) | `libs/common-event/src/outbox.rs:130,210`；归档 `outbox_archive.rs:120-198` | 只随宿主事务 | |
| prue | MenuConfigStore | prue_menu_configs | `service/menu_config_svc.rs:107-381`（publish 事务 `:241-289` 三方言） | ✔（单表内两语句事务） | |

## 3. 聚合边界说明（要点）

1. **TokenStore（既有）**：三张 TTL 表、每方法单条 SQL、无跨表事务——最低风险样板。`consume_auth_code` 是原子 `UPDATE ... WHERE consumed_at IS NULL AND expires_at > NOW()` 后回读，语义必须保留。
2. **OAuthClientStore**：单表全 CRUD；运行时热路径仅 `routes/access.rs:102` find_by_id；`main.rs:70` 启动空表 seed 4 个默认客户端（`oauth_client_svc.rs:120-194`）。无事务。
3. **BootstrapTokenStore**：管理 API 每个 handler `begin()` 后 `find_by_owner_for_update` → `*_tx` → `record_audit_tx`（`bootstrap_token.rs:735-864`）；主表+审计表必须一起抽。
4. **ServiceJwtGrantStore**：`*_tx` 函数族 + audit 同事务；**注意跨聚合读**——`ensure_system_grants` 会读 `token_bootstrap_tokens` 校验 owner（`service_jwt_grant.rs:176`），grants 与 bootstrap 两 Store 分离时需保留该跨 Store 调用。
5. **FileMetadataStore（既有）**：COUNT 与列表共享 `push_file_filters!`（含 `and_tenant` scope）；上传无 DB 事务。
6. **PresignUrlStore**：全部 SQL 仅 4 处；删除/清理跨两表但无事务（幂等重试兜底，`file.rs:257-259,384-386`）。边界二选一：与 file_files 合并 FileStore，或独立两个 Store 接受现状。
7. **audit 三聚合**：互不共表可独立成 Store；operation/login 只覆盖读+清理（写路径不存在）；events 只有幂等 upsert 写。`audit_api_access_logs` 无代码引用（孤儿）。
8. **AnnouncementStore**：db.rs 是事实 DAL；publish 三段式（tx1 锁行→本地投影解析→tx2 幂等 deliveries+status+outbox，`:660-674` 注释）。reads 表与 announcements 弱耦合但 join 同属用户视图，建议同 Store。
9. **ProjectionStore**：与 AnnouncementStore 的耦合点仅 publish 调 resolve_users_by_scopes（`db.rs:695`）——可独立。
10. **iam SessionStore**：refresh **不轮换** token（`auth_svc.rs:320` 返回原值）；login_logs 只增不删；无共同事务——低风险。
11. **iam RoleStore+PermissionStore**：RBAC 四表共读共写极重（assign_permissions 全量替换 tx、tenant_register 六表 tx、permission delete + perm_changed 同事务 enqueue）——**最难拆的聚合**。
12. **iam BootstrapStore**：request 行个位数，但事务横跨 users/roles/user_roles/tenants；与 TenantStore/RoleStore 边界交织，切片应靠后。
13. **prue MenuConfigStore**：单表 CRUD+发布（ETag 乐观锁 `service/etag.rs` 维护）；三方言共一套 SQL 模板（`json_cast` 差异 `:207`）；已有 sqlite::memory: 测试先例。

## 4. 行数规模假设（依据线索）

| 规模 | 表 | 依据 |
|---|---|---|
| 个位数~小 | token_oauth_clients（seed 4）、token_bootstrap_tokens（每服务 1 行）、token_service_jwt_grants（SYSTEM_GRANTS）、两张 audit 表、iam_permissions（seed）、iam_bootstrap_init_requests、ntf_templates（seed 1）、prue_menu_configs | seed/COUNT 固定 |
| 中（随用户/租户） | iam_users（大表，列表分页+COUNT）、iam_roles、iam_tenants、iam_user_roles/role_permissions/user_org_units/org_units、ntf_user_projection | 租户模型 |
| 大（单调增长，**无应用内清理**） | ntf_announcement_deliveries（用户×公告，**该库最大表候选**）、ntf_event_idempotency、ntf_announcements（欢迎公告随用户数线性）、token_auth_codes/revoked_jtis/refresh_markers（TTL 查询过滤但无 DELETE）、iam_refresh_tokens（置位不删）、iam_login_logs、iam_one_time_tokens、audit_events | expires_at 索引暗示曾有/计划有外部清理 |
| 有清理/归档 | file_files（cleanup_expired 批删）、file_presign_urls（短 TTL 清理）、audit_operation_logs（90/365/2555 天保留策略 `retention.rs:17-19`）、iam_outbox_events（归档→archive 表→PURGE 删） | 应用内任务 |
| append-only 小 | token_*_audit ×2 | 每次管理操作 1 行 |

## 5. 显式不确定点（切片时须注意）

1. **audit_operation_logs / audit_login_logs 无应用内写路径**：consumer 只写 audit_events（`consumer.rs:1-3` 注释「Replaces the old synchronous HTTP write endpoints」）。两表生产数据来源在仓库外或历史版本；Store 只覆盖读+清理。
2. **孤儿表**：`iam_menus`（迁移建表、src 零引用）与 `audit_api_access_logs`（仅模型文件存在）。测试提速不涉及；是否删表属另立业务决策。
3. **TTL 表无清理**是否补清理任务属运维决策，测试种数据按「持续增长」假设。
4. **ntf_outbox_events 未见归档**（iam 侧有 archive，ntf 侧无对应物）。
5. iam `refresh` 不轮换 refresh token，与 token-service 的 marker 语义不同，勿混淆两会话模型。
6. token `ensure_system_grants` 读 `token_bootstrap_tokens`（`service_jwt_grant.rs:176`）是 grants↔bootstrap 唯一跨聚合读；两 Store 分离需保留调用或注入依赖。
7. 迁移 mysql/postgres 双方言齐全；prue 另有 sqlite 且表集一致；无模板变量生成表名的迁移（`{{...}}` 均为消息正文占位符）。
