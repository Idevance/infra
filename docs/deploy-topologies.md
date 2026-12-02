# 部署拓扑与跨主机部署指南（deploy topologies）

> 事实基线：2026-12-02 ｜ 真相源：`examples/docker-deploy*/`、`infrastructure/infra-postgres/`、`infrastructure/infra-mysql/`、`infrastructure/observability/`。
> 旧的 `infrastructure/{infra,services,observability}/` 三目录与 `scripts/start-prod.sh` 已于 2026-11-09 部署重构中删除，本文按当前目录结构重写。

## 当前部署形态（三种模式）

| 模式 | 拓扑 | 入口 | 适用 |
|------|------|------|------|
| **A 单机全栈** | 一台机，project `superpowers-full` | `examples/docker-deploy-full/start.sh` | 生产单机、联调、演示 |
| **B 仅业务服务** | 中间件由他机/他组提供，project `superpowers-svc` | `examples/docker-deploy/start.sh` | 复用现成 PostgreSQL / Redis / RabbitMQ |
| **C 分置多机** | infra 单元、observability 单元、services 单元各占一台（或任意子集同机） | 各自目录的 `start.sh --remote` | 生产分机、隔离部署 |

- 同机组合走共享 `superpowers` 网络（容器名 DNS）；`infra-postgres` / `infra-mysql` / `observability` 三个基础设施单元的 project 名均为 `lmms-infra` / `superpowers-obs`，跨机时一切跨组流量改走**宿主端口发布 + IP 指向**，由 `*.remote.yml` 片与 env 完成。
- 方言选择：基础设施二选一——PG 用 `infrastructure/infra-postgres/`（默认，宿主导出 5434），MySQL 用 `infrastructure/infra-mysql/`（宿主 33306 / Redis 36379，见其 `.env`）。镜像侧 PG 变体带 `-pg` 后缀。

## 模式 C：分置多机

### 每台机的操作（目录即部署单元）

```bash
# ── 分发（任选 scp / rsync / git 同步） ─────────────────────────────
scp -r infrastructure/infra-postgres/   infra-host:~/lmms/    # 或 infra-mysql
scp -r infrastructure/observability/    obs-host:~/lmms/      # 可选
scp -r examples/docker-deploy/          svc-host:~/lmms/      # 业务服务单元

# ── infra 机 ────────────────────────────────────────────────────────
cd ~/lmms/infra-postgres && cp .env.example .env   # 改中间件口令
./start.sh --remote                                 # remote 片发布宿主端口供他机访问

# ── services 机（env 按「跨主机寻址契约」填他机 IP） ─────────────────
cd ~/lmms/docker-deploy && cp .env.example .env
#   另建 .env.prod 写跨主机覆盖块（见下节）；seed 文件按 start.sh 校验提示准备
./start.sh --remote

# ── obs 机（CONSUL_HOST_IP 指回 infra 机） ──────────────────────────
cd ~/lmms/observability && cp .env.example .env
./start.sh --remote                                 # 指标 + 链路 6 服务
./start.sh --remote --logs                          # 叠加 loki + promtail（+2 服务）
```

- 各目录内 `start.sh` 选片：`--remote` 发布宿主端口，`--logs` 叠加日志栈，其余 args 透传 compose；`stop.sh` 对应 down（`--volumes` 清数据卷）。
- env 加载：infra / services 单元只读本目录 `.env`（必需）+ `.env.prod`（可选）；observability 单元 env 向上回退到仓库根 `.env`。
- 同机组合（如 infra + obs 同机、services 异机）：同机的单元不带 `--remote`，走共享网络容器名。

### 跨主机寻址契约（services 机的 `.env.prod` 覆盖块）

```bash
# infra 机中间件（端口由 *.remote.yml 发布）
CONSUL_ADDR=http://<infra-ip>:8500        # 服务自注册 + consul-template
SERVICE_ADDRESS=<services 机 LAN IP>      # consul 健康检查回拨地址（必填！空值 = 容器
                                          # hostname，只有 infra 机自己能解析到）
REDIS_HOST=<infra-ip>
RABBITMQ_HOST=<infra-ip>
DATABASE_URL=postgres://<user>:<pass>@<infra-ip>:5432/<db>   # PG 形态（容器内 5432）
OTEL_EXPORTER_OTLP_ENDPOINT=http://<obs-ip>:4317             # obs 缺席时留默认，
                                                             # 导出失败不阻塞业务
```

机制说明（为什么不用改配置文件）：

- services → infra 中间件寻址本来就是 env（`REDIS_HOST` / `RABBITMQ_HOST` / `DATABASE_URL`），指 IP 即可；
- `CONSUL_ADDR` / `SERVICE_ADDRESS` / `OTEL_EXPORTER_OTLP_ENDPOINT` 已在 services compose 中参数化；
- prometheus 的 consul SD 与 consul-template 写死 `consul:8500` 容器名——obs 单元的 remote 片用 `extra_hosts: ["consul:${CONSUL_HOST_IP}"]` 把名字映射到 infra 机 IP，零配置改动。

### 防火墙清单

| 机器 | 放行（入站） | 用途 |
|------|--------------|------|
| infra 机（PG） | 8500 8502 5434 6379 5672 15672 | services / obs 跨主机访问中间件 + consul UI（PG dev overlay 宿主导出 5434） |
| infra 机（MySQL） | 8500 8502 33306 36379 5672 15672 | 同上，MySQL 单元实际 `.env` 端口 |
| services 机 | 3000 + `--remote` 片保留的业务端口 + metrics 口 | gateway 对外、consul 健康检查回拨、prometheus 抓取（经 consul SD 拿 `SERVICE_ADDRESS`；prod 片只留 3000） |
| obs 机 | 4317 4318 | services 机 OTLP 上报 |

### 已知边界（诚实声明）

- **日志**：promtail 只发现**本机** docker 容器。obs 机上的 Loki 收不到 services 机的容器日志。跨主机要聚合日志时，在 services 机临时跑一个 promtail sidecar（`LOKI_URL=http://<obs-ip>:3100`，docker socket 只读挂载）。trace（Jaeger）与 metrics（consul SD）不受影响。
- **obs 缺席**：不部署 observability 单元时 services 照常运行——OTLP 导出失败静默重试不阻塞业务。
- **OTel 覆盖缺口**：当前 compose 只给 gateway / token / iam / notification / file 五个服务配了 OTLP endpoint；audit、prue_backend 与 outbox publisher 仅有本地 JSON 日志（详见 `docs-site/guides/observability.md`）。

## 场景：先在测试服务器部署 infra(+obs)，本地开发服务

> 中间件与服务发现放服务器，本地宿主机只 `cargo run` 业务服务。

```bash
# ── 服务器侧（一次性） ───────────────────────────────────────────
cd infrastructure/infra-postgres
cp .env.example .env
./start.sh --remote                        # 中间件端口发布到宿主（PG 5434）
# 可选：cd infrastructure/observability && ./start.sh

# ── 本地开发机（一次性准备） ────────────────────────────────────
# env 覆盖块（IP 换成服务器地址）：
#   CONSUL_ADDR=http://192.168.2.10:8500
#   SERVICE_ADDRESS=<本机 LAN IP>
#   REDIS_HOST=192.168.2.10
#   RABBITMQ_HOST=192.168.2.10
#   DATABASE_URL=postgres://postgres:<pass>@192.168.2.10:5434/coder   # 注意 dev 导出 5434
#   OTEL_EXPORTER_OTLP_ENDPOINT=http://192.168.2.10:4317   # obs 部署了才填

# 本地起服务（连服务器中间件）
cd services/iam-service && cargo run
```

- 防火墙反向要求：服务器 consul（8500）要能回拨本机 `SERVICE_ADDRESS:SERVICE_PORT` → 本机放行服务端口；本机访问服务器中间件端口见上表。
- 单元测试不受影响：`digua_common_consul` 的契约是 `SERVICE_NAME` 未设 ⇒ 禁用注册——`cargo test` 不会尝试连任何 consul。

## 开发 → 发布链路

```
写 Rust / 单元测试（cargo test；WP-1C 后 HTTP 测试走注入 InMemory store）
  → 发布 SDK（crate → kellnr；npm 包 → 内部 registry；Java → Maven；下游按包升级接新）
  → 发布 docker image（coder release images --push：<ver> 与 <ver>-pg 双变体，api-gateway 仅 <ver>）
  → .image.env 自动更新 → 提交 diff（版本变化在 git 里可见），下游整目录覆盖即完成升级
```

- 发布命令与门禁见根 `README.md`「部署与发布」节与 `packages/cli`。

## 镜像引用与版本钉版（.image.env）

> 2026-11-09 起两个示例部署单元的镜像引用为**整名变量 + 单一真相源文件**。设计见 `docs/superpowers/specs/2026-11-09-image-env-driven-deploy-design.md`。

### 两个示例部署单元

| 目录 | 组成 | project 名 | 用途 |
| --- | --- | --- | --- |
| `examples/docker-deploy/` | services（7 服务 + 2 outbox publisher） | `superpowers-svc` | 中间件已由他机/他组提供时，只跑业务 |
| `examples/docker-deploy-full/` | **infra（4）+ observability（6，`--logs` 再 +2）+ services + nginx** | `superpowers-full` | 单机全栈，整目录 copy 即部署 |

两者**同一套**机制：compose 的 `image:` 只写整名变量，值在各自的 `.image.env`；`start.sh` 加载 `.env` → `.env.prod` → `.image.env`（最后，权威），并把三者以 `--env-file` 透传。平台镜像段由发布命令统一写入，**两个单元逐字一致**。

### `.image.env` 的两段

| 段 | 内容 | 维护方式 |
| --- | --- | --- |
| 平台镜像 | `IMAGE_API_GATEWAY` / `IMAGE_TOKEN_SERVICE` …（7 个） | **机器生成**：`coder release images` / `scripts/update-image-env.js`，版本来自根 `Cargo.toml` |
| 基础镜像 | `IMAGE_CONSUL` / `IMAGE_POSTGRES` / `IMAGE_PROMETHEUS` …（12 个，仅 full 单元） | **手工维护**：首次写默认值（内网 `official/` 源），之后改哪行保留哪行（升级 postgres 主版本、换源都改这里） |

- compose 的 `image:` 一律写成 `${IMAGE_FILE_SERVICE:?…}` —— 只写变量名，`:?` 必填语法保证缺变量时 compose 直接报错，不会静默展开成非法镜像名。
- **版本号来源**：根 `Cargo.toml` 的 `[workspace.package].version`（8 个 `services/*` 用 `version.workspace = true` 继承）。`release.toml` 只放方言 / 镜像源 / SDK 目标。注意 `prue_backend` 的镜像名是 `prue-admin-backend`。
- 发布新镜像后的固定动作：

  ```bash
  # 1) 改版本（唯一真相源）：编辑根 Cargo.toml 的 [workspace.package].version
  # 2) 体检：node packages/cli/bin/coder.js release status
  # 3) 构建并推送；成功后自动更新两个部署单元的 .image.env
  node packages/cli/bin/coder.js release images --push
  # 4) 发布 SDK（各生态版本独立）
  node packages/cli/bin/coder.js release sdk all --dry-run
  node packages/cli/bin/coder.js release sdk all
  # 5) 提交 .image.env 的 diff，打 git tag v<version>（tag 带 v，镜像 tag 不带 v）
  ```

- 门禁：`node scripts/update-image-env.js --check` —— `.image.env` 是否与**服务 crate 版本 + release.toml 参数**一致、基础镜像变量是否齐全。⚠ 它不会从 `.image.env` 自身反推版本——否则"改了 Cargo 版本但没更新钉版"查不出来。

### 全栈单元的启停

```bash
cd examples/docker-deploy-full
cp .env.example .env          # 填中间件口令与 bootstrap token
./start.sh                    # 全栈（prod 片：业务端口只留 gateway:3000）
./start.sh --logs             # 叠加 loki + promtail
./start.sh --remote           # 跨主机分置（保留业务端口供 consul 回拨）
./stop.sh --volumes           # 连数据卷一起清（清库/清监控数据）
```

入口：gateway `:3000`｜Grafana `:3001`｜Prometheus `:9090`｜Jaeger `:16686`｜Consul `:8500`
