# api-gateway

API 网关服务，Rust + Axum，负责路由、JWT 校验、Redis 黑名单、Consul 服务发现。

## 目录结构

```
services/api-gateway/
├── Cargo.toml
├── Dockerfile
├── src/
│   ├── main.rs           # 入口、CLI（validate/serve）、proxy_handler、SIGHUP/admin reload
│   ├── lib.rs            # 模块聚合、AppState、create_app
│   ├── cli.rs            # clap 子命令
│   ├── config.rs         # GatewayConfig / RouteConfig / EgressTarget
│   ├── routes_loader.rs  # 扫描 *.router.toml，校验 upstream/downstream 模板变量集对齐
│   ├── template.rs       # upstream/downstream 路径模板解析（{var} 占位符）
│   ├── router.rs         # 转发到下游服务（用 cfg.egress_map 解析 host:port）
│   ├── blacklist.rs      # Redis 黑名单（jti / sub 检查）
│   ├── perm_epoch.rs     # 权限 epoch 校验（iat < perm_epoch → 401）
│   ├── perm_epoch_cache.rs # perm_epoch 进程内缓存 + Redis 兜底
│   ├── perm_consumer.rs  # iam.permission.changed RabbitMQ 兜底消费者
│   ├── resilience_metrics.rs # ResilientClient 指标导出
│   ├── openapi.rs        # utoipa OpenAPI schema 注册
│   ├── bin/              # 额外二进制入口
│   └── middleware/       # auth_middleware、rate_limit
└── tests/                # 集成测试
```

## CLI

```bash
# 校验路由（不改配置）
cargo run -p api_gateway -- validate --routes services/api-gateway/config/routes

# 启动网关
cargo run -p api_gateway -- serve \
  --routes services/api-gateway/config/routes \
  --admin-port 9090
```

`admin-port = 0` 关闭 admin 端口。POSIX 下还监听 `SIGHUP` 热重载路由。

## 全局配置文件

`main.rs` 用 `config` crate 从以下位置加载全局配置：

| 优先级 | 来源 | 说明 |
|---|---|---|
| 1 | `config/api-gateway.{toml,json,yaml,...}` | 本地文件，相对工作目录 |
| 2 | `GW_*` 环境变量 | 见下表 |

### 文件路径

- 默认相对路径：`config/api-gateway`（不带后缀）
- 仓库内实际配置文件：`services/api-gateway/config/api-gateway.toml`（权威源）
- 容器内通常挂载到 `config/api-gateway/`

### 环境变量

前缀 `GW`，单下划线连接嵌套字段与字段名（由 `src/config.rs::apply_env_overrides` 手写映射，非 `config` crate 自动绑定）：

| 环境变量 | 对应字段 | 默认值 |
|---|---|---|
| `GW_SERVER_HOST` | `server.host` | `0.0.0.0` |
| `GW_SERVER_PORT` | `server.port` | `3000` |
| `GW_REDIS_URL` | `redis.url` | `redis://127.0.0.1:6379` |
| `GW_REDIS_PREFIX` | `redis.prefix` | `superpowers:` |
| `GW_CONSUL_ADDR` | `consul_addr` | `http://127.0.0.1:8500` |
| `GW_JWKS_URL` | `jwks_url` | `http://127.0.0.1:4000/.well-known/jwks.json` (代码默认；部署时 docker-compose 覆盖为 `http://token-service:8082/.well-known/jwks.json`) |
| `GW_ISSUER` | `issuer` | `superpowers-token-service` |
| `GW_ROUTES_DIR` | `routes_dir` | `/app/config/routes` |
| `GW_EVENT_BUS_URL` | `event_bus_url` | `amqp://guest:guest@localhost:5672/%2f` |
| `GW_PERM_EPOCH_TTL_SEC` | `perm_epoch_ttl_sec` | `900` |

> **历史注记**：此前采用 `GW_SERVER__HOST` / `GW_REDIS__PREFIX` 这类双下划线是为了绕开 `config::Environment` 把每个 `_` 当成嵌套分隔符的行为。2026-07 起改为手写映射，双下划线的 env 名一律不再识别；请使用上表的单下划线形式。

其他常用环境变量：

| 变量 | 用途 |
|---|---|
| `RUST_LOG` | tracing 日志级别，默认 `api_gateway=debug,info` |

### 配置示例

`config/api-gateway.toml`：

```toml
[server]
host = "0.0.0.0"
port = 3000

[redis]
url = "redis://localhost:6379"
prefix = "superpowers_"

consul_addr = "http://localhost:8500"
jwks_url = "http://localhost:8082/.well-known/jwks.json"
issuer = "superpowers-token-service"
```

## 路由文件

`--routes` 指定目录，扫描 `*.router.toml` 按文件名排序加载，重复 `match` 启动失败。

`services/api-gateway/config/routes/`（权威源；`examples/docker-deploy{,-full}` 持有钉版拷贝）：

- `audit.router.toml`
- `auth.router.toml`
- `file.router.toml`
- `iam.router.toml`
- `notification.router.toml`
- `permissions.router.toml`
- `prue_backend.router.toml`
- `roles.router.toml`
- `token.router.toml`
- `user.router.toml`

### Route 字段

| 字段 | 类型 | 必填 | 说明 |
|---|---|---|---|
| `upstream` | string | 是 | 上游 URL 模板，匹配 `GET/POST /api<upstream>`；用 `{name}` 占位符，如 `/v1/iam/users/{rest}` |
| `downstream` | string | 是 | 下游 URL 模板；占位符变量集必须与 `upstream` 完全一致，如 `/iam/users/{rest}` |
| `service` | string | 是 | 下游服务名（对应 `cfg.egress_map` 的 key） |
| `public` | bool | 否 | `true` 跳过 JWT 校验，默认 `false` |
| `ws` | bool | 否 | `true` 标记 WebSocket 路由，开启协议升级透传 |
| `headers` | table | 否 | 透传时注入的额外 header（key/value 都是字符串） |
| `timeout_ms` | u64 | 否 | 可选 per-route 单次请求超时（毫秒）。当 `Some(ms)` 时，调到上游的 `ResilientClient` 用该值覆盖单次发送与整体超时；缺省 `None` 走全局 `resilience.timeout_ms`（默认 3000）。适用 LLM/长 RPC 等需要比默认 3s 更长容忍时间的端点。 |

### 路由示例

```toml
# upstream → downstream 一一对应，占位符变量集必须一致
[[route]]
upstream   = "/v1/iam/users/{rest}"
downstream = "/iam/users/{rest}"
service    = "iam-service"
public     = false

# WebSocket 路由示例
[[route]]
upstream   = "/v1/notification/ws"
downstream = "/notification/ws"
service    = "notification-service"
ws         = true

# 注入额外 header（e.g. 灰度 / 审计标记）
[[route]]
upstream   = "/v1/iam/auth/logout"
downstream = "/iam/auth/logout"
service    = "iam-service"
public     = true
headers    = { X-Auth-Audit = "logout" }
```

## 热重载

两种方式，运行时无需重启：

- `POST http://<host>:<admin-port>/__admin/reload`
- POSIX `kill -HUP <pid>`

## 端点

- `GET /health` — 健康检查
- `GET /metrics` — Prometheus 指标端点
- `GET /swagger-ui` — Swagger UI 文档
- `GET /api-docs/openapi.json` — OpenAPI 规范
- `/*`（嵌套在 `/api`） — 反向代理入口
- `POST /__admin/reload`（`admin-port`，仅 `serve` 子命令启用）

## 约束

- 沙箱内不可执行 `cargo build/test`，需在带 `vcvarsall x64` 的 PowerShell 跑
- 不要回退 `aws_lc_rs` 到 `ring`
- 改 `routes/*.router.toml` 后必须先 `validate` 再提交

## docker-compose 部署

不在服务目录内单独编排。api-gateway 由以下部署单元统一编排：

- 本机开发：`infrastructure/lmms-dev/`（挂载 `services/api-gateway/config/`）
- 自包含部署：`examples/docker-deploy{,-full}/`（挂载各自钉版拷贝）

依赖：Consul、Redis（黑名单）、token-service（JWKS），同一 external network `superpowers`。

运维速查：

```bash
# 校验路由（容器外）
cargo run -p api_gateway -- validate --routes services/api-gateway/config/routes

# 校验路由（容器内）
docker exec <gateway容器> /app/api_gateway validate --routes /app/config/api-gateway/routes

# 热重载路由（admin-port 仅 serve 子命令启用）
curl -X POST http://localhost:<admin-port>/__admin/reload
```
