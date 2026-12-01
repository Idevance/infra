#!/usr/bin/env bash
# start.sh —— 全栈自包含部署单元（infra + observability + services）
# ─────────────────────────────────────────────────────────────────────────────
# 用法：
#   ./start.sh             # prod 片（业务端口只留 gateway :3000）；仓内自动 --build
#   ./start.sh --remote    # 跨主机分置片（保留业务端口供 consul 回拨）+ 自动 --no-build
#   ./start.sh --logs      # 叠加日志栈（loki + promtail）
#   ./start.sh --build     # 强制 build（覆盖自动检测）
#   ./start.sh --no-build  # 强制跳过 build（覆盖自动检测）
#   ./start.sh --force-recreate  # 透传其余 docker compose up 参数
#
# env 加载（后者覆盖前者，仅同目录）：
#   1. .env       —— 环境配置（IP / 口令 / 拓扑）
#   2. .env.prod  —— 运维覆盖层（可选；缺失不阻塞）
#   3. .image.env —— **镜像钉版**（平台镜像机器生成 + 基础镜像手工维护），最后加载 → 权威
#
# compose 的 image: 只引用 ${IMAGE_*}，值来自 .image.env；缺变量直接报错。
# ─────────────────────────────────────────────────────────────────────────────
set -uo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT="superpowers-full"
BASE="docker-compose-services"
OVERLAY="prod"
BUILD_ARG=""
WITH_LOGS=0
UP_ARGS=()

for arg in "$@"; do
  case "$arg" in
    --remote)   OVERLAY="remote" ;;
    --prod)     OVERLAY="prod" ;;
    --logs)     WITH_LOGS=1 ;;
    --build)    BUILD_ARG="--build" ;;
    --no-build) BUILD_ARG="--no-build" ;;
    --help|-h)  grep '^#' "$0" | sed '1d;$d' | sed 's/^# \{0,1\}//'; exit 0 ;;
    *)          UP_ARGS+=("$arg") ;;
  esac
done

log()  { echo "[start:$PROJECT] $*"; }
die()  { echo "[start:$PROJECT] FATAL: $*" >&2; exit 10; }

# ── 基础文件校验 ─────────────────────────────────────────────────────────────
[[ -f "$DIR/$BASE.yml" ]] || die "$BASE.yml not found next to start.sh"
[[ -f "$DIR/$BASE.$OVERLAY.yml" ]] || die "overlay $BASE.$OVERLAY.yml not found"

IMAGE_ENV="$DIR/.image.env"
[[ -f "$IMAGE_ENV" ]] || die ".image.env not found in $DIR（生成：node scripts/update-image-env.js）"

# ── 自动 build / image 模式检测 ──────────────────────────────────────────────
# 仓内开发：$DIR/../../services/file-service/Dockerfile 存在 → --build
# 远程部署：该路径不存在（目录被拷出仓） → --no-build（用 registry 镜像）
if [[ -z "$BUILD_ARG" ]]; then
  if [[ -f "$DIR/../../services/file-service/Dockerfile" ]]; then
    BUILD_ARG="--build"
  else
    BUILD_ARG="--no-build"
  fi
fi
log "mode: $BUILD_ARG (overlay: $OVERLAY, logs: $WITH_LOGS)"

# ── env 分层加载 ─────────────────────────────────────────────────────────────
load_env() {
  local f="$1"
  [[ -f "$f" ]] || return 0
  set +u; set -a
  # shellcheck disable=SC1090
  source "$f"
  set +a; set -u
  log "env: $f"
}
load_env "$DIR/.env"
load_env "$DIR/.env.prod"
load_env "$IMAGE_ENV"

# ── REQUIRED 校验 ────────────────────────────────────────────────────────────
for v in DATABASE_URL RABBITMQ_DEFAULT_PASS POSTGRES_PASSWORD \
         IAM_DEV_BT TOKEN_DEV_BT NOTIFICATION_DEV_BT AUDIT_DEV_BT \
         PRUE_DEV_BT GATEWAY_DEV_BT FILE_DEV_BT; do
  [[ -z "${!v:-}" ]] && die "env var $v empty (set in .env)"
  [[ "${!v}" == "__SET_BY_OPS__" ]] && die "env var $v still __SET_BY_OPS__ placeholder"
done

for v in IMAGE_API_GATEWAY IMAGE_TOKEN_SERVICE IMAGE_IAM_SERVICE \
         IMAGE_NOTIFICATION_SERVICE IMAGE_FILE_SERVICE IMAGE_AUDIT_SERVICE \
         IMAGE_PRUE_BACKEND IMAGE_CONSUL IMAGE_REDIS IMAGE_RABBITMQ IMAGE_POSTGRES \
         IMAGE_PROMETHEUS IMAGE_ALERTMANAGER IMAGE_GRAFANA IMAGE_CONSUL_TEMPLATE \
         IMAGE_OTEL_COLLECTOR IMAGE_JAEGER IMAGE_NGINX; do
  [[ -z "${!v:-}" ]] && die "env var $v empty (set in .image.env)"
done
if [[ "$WITH_LOGS" == "1" ]]; then
  for v in IMAGE_LOKI IMAGE_PROMTAIL; do
    [[ -z "${!v:-}" ]] && die "env var $v empty (set in .image.env; needed by --logs)"
  done
fi

# ── 服务身份 seed 预检（WP-LMMS-CONSUMER-BOOTSTRAP-FIX1，fail-closed）────────
# token-service 以 :ro 挂载 seed 文件（SERVICE_BOOTSTRAP_FILE），缺失即拒绝启动；
# 这里提前拦截并给出明确的首次部署指引，而不是让容器起来后报配置错误。
SEED_FILE="$DIR/config/token-service/service-bootstrap.json"
if [[ ! -f "$SEED_FILE" ]]; then
  die "service bootstrap seed file missing: $SEED_FILE
  -> cp config/token-service/service-bootstrap.json.example config/token-service/service-bootstrap.json
     then replace each token with a strong random value (iam/notification values
     must equal IAM_DEV_BT / NOTIFICATION_DEV_BT in .env)
     rules: see config/token-service/README.md"
fi

# ── seed 内容预检（FIX2，fail-fast 早失败）───────────────────────────────────
# 权威校验在 token-service 启动时（is_placeholder_token / parse_seed_file，
# 不合法即拒绝启动）；这里用同一清单做部署前置拦截，让错误在 docker up
# 之前可见。**消息绝不回显 token 值。**
if grep -qiE '"token"[[:space:]]*:[[:space:]]*"[^"]*change_me' "$SEED_FILE"; then
  die "service bootstrap seed file still contains a CHANGE_ME placeholder token
  -> replace every token with an independently generated strong random value
     (see config/token-service/README.md)"
fi
if grep -qi '"token"[[:space:]]*:[[:space:]]*"__SET_BY_OPS__"' "$SEED_FILE"; then
  die "service bootstrap seed file still contains a __SET_BY_OPS__ placeholder token
  -> replace every token with an independently generated strong random value
     (see config/token-service/README.md)"
fi
# 多个 owner 共用同一 token 值 → 拒绝（与 token-service 判重语义一致：按值）。
DUP_TOKENS="$(grep -oE '"token"[[:space:]]*:[[:space:]]*"[^"]*"' "$SEED_FILE"   | sed -E 's/^.*"([^"]*)"$/\1/' | sort | uniq -d)"
if [[ -n "$DUP_TOKENS" ]]; then
  die "service bootstrap seed file has multiple owners sharing one token
  -> every owner must use its own independently generated secret
     (see config/token-service/README.md)"
fi

for v in SERVICE_BOOTSTRAP_TOKENS SERVICE_BOOTSTRAP_OWNERS; do
  # 语义（与 PowerShell / token-service SeedConfig 一致）：
  # 未设置、已设置但空串 → 未配置（放行）；非空 → 已配置（拒绝）。
  if [[ -n "${!v:-}" ]]; then
    die "legacy env $v is set but no longer read (superseded by SERVICE_BOOTSTRAP_FILE since PR #30)
  -> migrate the CSV pairs 1:1 into $SEED_FILE and remove both CSV envs from .env"
  fi
done

# ── compose env 文件（手工执行 compose 时也能复现同一份展开） ────────────────
COMPOSE_ENV_ARGS=()
for f in "$DIR/.env" "$DIR/.env.prod" "$IMAGE_ENV"; do
  [[ -f "$f" ]] && COMPOSE_ENV_ARGS+=(--env-file "$f")
done

# ── compose 文件链 ───────────────────────────────────────────────────────────
COMPOSE_FILES=(-f docker-compose.yml -f "$BASE.$OVERLAY.yml")
[[ "$WITH_LOGS" == "1" ]] && COMPOSE_FILES+=(-f docker-compose-observability.logs.yml)

# ── 启动 ─────────────────────────────────────────────────────────────────────
docker network create superpowers >/dev/null 2>&1 || true

cd "$DIR"
log "up (overlay: $OVERLAY, $BUILD_ARG)..."
docker compose -p "$PROJECT" "${COMPOSE_ENV_ARGS[@]+"${COMPOSE_ENV_ARGS[@]}"}" \
  "${COMPOSE_FILES[@]}" \
  up -d $BUILD_ARG ${UP_ARGS[@]+"${UP_ARGS[@]}"} \
  || { echo "[start:$PROJECT] FATAL: up failed" >&2; exit 20; }

n=$(docker compose -p "$PROJECT" ps --services 2>/dev/null | wc -l)
log "running: $n services — gateway :3000 | grafana :3001 | prometheus :9090 | jaeger :16686 | consul :8500"
