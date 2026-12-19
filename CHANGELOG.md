# Changelog

本文件记录面向下游消费者（ai-pm / smark-sem / smark-artifact-service 及部署方）的显著变更。
格式参考 Keep a Changelog；版本号遵循 SemVer。

## [1.0.0] — 2026-12-19

版本号调整（Owner 指示，2026-12-19；对齐 Idevance 1.0 alpha 发布目标），
未随镜像发布——正式发布仍按 release.toml 流程走 `coder release images --push` + `v1.0.0` tag。

### Changed

- **平台发布版本 1.9.0 → 1.0.0**：仅调整根 Cargo.toml `[workspace.package].version`
  （7 个 services/* 经 `version.workspace = true` 继承，镜像 tag 随之为 1.0.0）；
  Cargo.lock、两处 `.image.env`、4 个 openapi.yaml（token/iam/audit/file，
  走 `CARGO_PKG_VERSION`）同步再生成。
- **SDK / libs 包版本不动**（release.toml 既定解耦原则，下游按包升级）：
  `idevance_http_client` / `idevance_file_sdk` 维持 1.10.0，其余 libs/* 与 npm / java 包维持 1.9.0。
- **品牌迁移 digua/kudi → idevance**（Owner 指示，2026-12-19）：24 个 Rust crate 包名
  （`digua_common_*` → `idevance_common_*` 等）、目录 `digua-http-client` → `idevance-http-client`、
  公开类型 `KudiWebClient`/`KudiHttpError`/`KudiHttpOptions` → `IdevanceWebClient` 等
  （旧名保留为 deprecated 类型别名，源兼容）；Java `io.digua` → `io.idevance`、
  `KudiHttpClient` 族 → `IdevanceHttpClient` 族、Maven 坐标同步；npm scope `@digua/*` → `@idevance/*`。
  **旧名发布物留在各 registry**（kellnr / Verdaccio / Reposilite），ai-pm 等下游按自身节奏迁移，
  迁移前旧依赖继续可用。该决策取代 BRAND-01 评估的"方案 C 分阶段"路线
  （评估以 crates.io 公网发布为约束；现发布已内网化，改名窗口不再受限）。
- **发布目标随 2026-12-19 Idevance 内网迁移调整**（192.168.2.* → 10.1.1.*，末位不变）：
  服务镜像 → `harbor.kudi.inter:8000/idevance`（Harbor）；Rust crates →
  `crates.kudi.inter:16444`（Kellnr，原 192.168.2.12:16444）；npm → `http://10.1.1.12:14873/`；
  Java Reposilite → `10.1.1.12:18181`。base/builder 镜像仍从 zhcoder 拉取（未迁移）。
- **旧 tag `v1.0.0` 已处置（Owner 方案 A，2026-12-19）**：历史 tag（2026-07-13，指向
  60c2e8b7）已从远程与本地删除；该提交仍是 main 历史的祖先（零数据损失），本地保留备份
  ref `refs/backup/old-v1.0.0-20260713`（指向原 tag 对象 9756027f）。正式发布直接打
  `v1.0.0` 无冲突。
- api-gateway / notification-service 的 openapi info version 为源码内写死的 "1.0.0"
  （与本次调整后恰好一致；机制上与其余 4 个服务的 `CARGO_PKG_VERSION` 派生不同源，
  已存在的漂移，本变更未触碰）。

## [1.9.0] — 2026-12-03

自 1.8.6 以来：一轮独立安全审计的全量修复、prue_backend 退役、方案 A 业务权限解耦，
以及统一多方言镜像后的首次正式发版。

### Security（WP-IAM-SECURITY-01，独立审计驱动，PR #59–#64）

- **FIX-A（IAM-P0）**：iam-service 强制 RBAC、`platform_admin` 边界与租户隔离；
  越权读写面全部收紧（#59/#60）。
- **FIX-B**：会话与缓存安全加固（session 绑定、缓存容量与失效口径；#61，
  遗留的缓存容量后续项见 docs/audit）。
- **FIX-C（token-service + api-gateway）**：token 类型隔离（user-jwt / service-jwt /
  resource-token 互不通用）、refresh 原子重放防护、吊销即时生效（P0-5/P0-8；#62）。
- **FIX-D（iam-service）**：V013 迁移幂等播种契约权限码并绑定 platform_admin /
  tenant_admin；登录 / refresh / claims 全链过滤禁用与软删的 role、permission、user
  （#63）。
- **FIX-E**：service-jwt audience 授权隔离、token 管理面管理员清单
  （`TOKEN_SERVICE_*_ADMINS`，空 = fail-closed）、JWKS 刷新加固、IAM 凭据轮换与
  check-spec 门禁（P1-1..4；#64）。
- **WP-RELEASE-FIX-2/3/4（#65–#67）**：多租户隔离与 RBAC 缺口收口（audit/prue/
  notification/iam）；6 个 Rust SDK 的 DTO、端点、token cache 与错误分类全量对齐；
  公网 Docker 发布解堵、路由/env 对齐、pg-sql 语料补齐。

### Removed

- **prue_backend 服务整体退役**（d1a8f285）：无真实消费方；gateway 路由 /
  egress_map / 可观测面同步清理。
- **方案 A 业务权限解耦（PR #70，breaking）**：移除全部 13 个 `PM_*` 业务权限码
  （契约 70 → 57 码）。LMMS 只承载平台自身权限码
  （`IAM_*`/`TOKEN_*`/`FILE_*`/`AUD_*`/`NTF_*`/`CFG_*`/`SYS_*`）；AI-PM 等业务方
  仅从 LMMS JWT 读取可信 `(tid, sub)`，业务权限一律由业务方自身数据库管治。
  下游不得再依赖 JWT `permissions` 中的任何 `PM_*` 码。

### Changed

- **服务身份 seed 统一走 `SERVICE_BOOTSTRAP_FILE`**（JSON 文件，token-service 只读
  挂载并按 owner 幂等播种）；旧 CSV env `SERVICE_BOOTSTRAP_TOKENS` /
  `SERVICE_BOOTSTRAP_OWNERS` 已下线——再设置会被 token-service 拒绝启动。
  消费方（含 ai-pm `pm-api`）按 owner 从同一份文件取自己的 bootstrap token。
- **统一多方言镜像**（1.8.6 起）：6 个服务镜像同时内置 MySQL 与 PostgreSQL 驱动，
  运行时按 DB 配置切换；镜像 tag 不再有 `-pg` 后缀。
- `digua_file_sdk`：`FileInfo.tenant_id` 由 `String` 改为 `i64`（对齐
  file-service 权威模型）；新增 `delete_file`；下载/上传错误体保留原始诊断。
- 首管理员 Bootstrap：`LMMS_INIT_PASSWORD` 未配置时 bootstrap 端点 404（fail-closed）；
  Bootstrap 完成后必须清空该值。

### 发布产物

- 6 个统一镜像：`zhcoder-docker-registry.com:8000/micro-server/{api-gateway,
  token-service,iam-service,notification-service,file-service,audit-service}:1.9.0`
- Rust crates（Kellnr）：`digua_common_jwt` / `digua_common_consul` / `digua_file_sdk` /
  `digua_token_sdk` / `digua_iam_sdk` / `digua_audit_sdk` / `digua_notification_sdk` @ 1.9.0
- npm 包（Verdaccio）：`@digua/contracts` / `@digua/http` 与 4 个 `*-services` SDK @ 1.9.0

## [1.8.6] — 2026-12-01

安全审计基线版本（本版本发布后发现的问题在 1.9.0 修复，见上）。
要点：统一多方言镜像、`SERVICE_BOOTSTRAP_FILE` 契约、JWT keystore 持久化、
token purpose claim（v1.7.0 起）、audit V002 迁移。
