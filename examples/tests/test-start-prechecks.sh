#!/usr/bin/env bash
# WP-LMMS-CONSUMER-BOOTSTRAP-FIX2 P2-02：两套部署单元 × start.sh / start.ps1
# 启动预检语义测试。
#
# 覆盖（每个脚本 × 每个部署单元）：
#   1. required env 不存在            → 预检失败（不到 up）
#   2. required env 存在但空串        → 预检失败（PowerShell 回归防线）
#   3. required env = __SET_BY_OPS__  → 预检失败
#   4. legacy CSV env 非空            → 预检失败
#   5. legacy CSV env 空串            → 视为未配置（放行到 up）
#   6. seed 文件缺 CHANGE_ME 替换     → 预检失败（占位值）
#   7. seed 文件多 owner 共用 token   → 预检失败（重复值）
#   8. 全部正常                       → 预检通过，到达 docker compose up
#
# 原理：沙盒临时目录 + stub `docker` 命令（记录调用、写 up marker、恒 0 退出），
# 被测脚本原样拷入运行——测试的是真实脚本，不是重构出的函数。
#
# 运行：bash examples/tests/test-start-prechecks.sh
# 退出码非 0 = 有用例失败。测试不打印任何真实凭证（沙盒值全是占位）。
set -u
cd "$(dirname "$0")"

REPO_ROOT="$(cd ../.. && pwd)"
PASS=0
FAIL=0
SBOX_ROOT="$(mktemp -d)"
trap 'rm -rf "$SBOX_ROOT"' EXIT

# ── stub docker（bash + cmd 两个形态，同一目录上 PATH）──────────────────────
STUB_BIN="$SBOX_ROOT/bin"
mkdir -p "$STUB_BIN"
cat > "$STUB_BIN/docker" <<'EOF'
#!/usr/bin/env bash
echo "$*" >> "$DOCKER_STUB_LOG"
for a in "$@"; do
  [[ "$a" == "up" ]] && touch "$DOCKER_STUB_UP_MARKER"
done
if [[ "${DOTLAST:-}" == "1" ]]; then printf 'api-gateway\ntoken-service\n'; fi
exit 0
EOF
chmod +x "$STUB_BIN/docker"
printf '@echo off\r\necho %%*>> "%%DOCKER_STUB_LOG%%"\r\necho %%* | findstr /C:"up -d" >nul && type nul > "%%DOCKER_STUB_UP_MARKER%%"\r\nexit /b 0\r\n' > "$STUB_BIN/docker.cmd"

# ── 沙盒构造 ────────────────────────────────────────────────────────────────
GOOD_SEED='{"services":[
  {"owner":"iam-service","token":"tok-iam-aabbccddeeff00112233"},
  {"owner":"token-service","token":"tok-token-112233445566778899"},
  {"owner":"ai-pm","token":"tok-aipm-ffeeddccbbaa99887766"}
]}'
PLACEHOLDER_SEED='{"services":[
  {"owner":"iam-service","token":"CHANGE_ME_strong_random_40chars"},
  {"owner":"ai-pm","token":"tok-ok"}
]}'
SHARED_SEED='{"services":[
  {"owner":"iam-service","token":"same-token-value-1"},
  {"owner":"ai-pm","token":"same-token-value-1"}
]}'

# 构造一个可跑预检的沙盒（compose 文件只需存在；env 全部给合法值）。
# $1 = 源单元目录（docker-deploy / docker-deploy-full）
# $2 = 沙盒 tag（bash / ps1）
# $3 = seed 内容（空 = 不放 seed 文件）
make_sandbox() {
  local unit="$1" tag="$2" seed="$3"
  local d="$SBOX_ROOT/$unit-$tag"
  rm -rf "$d"
  mkdir -p "$d/config/token-service"
  cp "$REPO_ROOT/examples/$unit/start.sh" "$d/"
  cp "$REPO_ROOT/examples/$unit/start.ps1" "$d/"
  : > "$d/docker-compose-services.yml"
  : > "$d/docker-compose-services.prod.yml"
  # IMAGE_* 超集：两个部署单元的全部 required image 变量（logs 变量本测试
  # 不触发 -Logs/--logs，不提供）。
  cat > "$d/.image.env" <<'EOF'
IMAGE_API_GATEWAY=repo/x
IMAGE_TOKEN_SERVICE=repo/x
IMAGE_IAM_SERVICE=repo/x
IMAGE_NOTIFICATION_SERVICE=repo/x
IMAGE_FILE_SERVICE=repo/x
IMAGE_AUDIT_SERVICE=repo/x
IMAGE_PRUE_BACKEND=repo/x
IMAGE_CONSUL=repo/x
IMAGE_REDIS=repo/x
IMAGE_RABBITMQ=repo/x
IMAGE_POSTGRES=repo/x
IMAGE_PROMETHEUS=repo/x
IMAGE_ALERTMANAGER=repo/x
IMAGE_GRAFANA=repo/x
IMAGE_CONSUL_TEMPLATE=repo/x
IMAGE_OTEL_COLLECTOR=repo/x
IMAGE_JAEGER=repo/x
IMAGE_NGINX=repo/x
EOF
  cat > "$d/.env" <<'EOF'
DATABASE_URL=postgres://x
RABBITMQ_DEFAULT_PASS=x
POSTGRES_PASSWORD=x
IAM_DEV_BT=x
TOKEN_DEV_BT=x
NOTIFICATION_DEV_BT=x
AUDIT_DEV_BT=x
PRUE_DEV_BT=x
GATEWAY_DEV_BT=x
FILE_DEV_BT=x
EOF
  [[ -n "$seed" ]] && printf '%s\n' "$seed" > "$d/config/token-service/service-bootstrap.json"
  echo "$d"
}

# 改沙盒 .env 里的一个键（UNSET = 删除该行）。
# 注意：脚本 load_env 会用 .env 覆盖进程 env，所以 env 状态用例必须改文件，
# 不能靠启动前注入进程 env。
patch_env() { # $1=dir $2=key $3=value|UNSET
  local f="$1/.env"
  grep -v "^$2=" "$f" > "$f.tmp" || true
  if [[ "$3" != "UNSET" ]]; then
    printf '%s=%s\n' "$2" "$3" >> "$f.tmp"
  fi
  mv "$f.tmp" "$f"
}

# 断言辅助：run_case <name> <期望 reach_up: yes|no> <期望消息 grep: 可空> <cmd...>
run_case() {
  local name="$1" want_up="$2" want_msg="$3"; shift 3
  local log up_marker
  log="$SBOX_ROOT/$(echo "$name" | tr ' /' '__').log"
  up_marker="$SBOX_ROOT/$(echo "$name" | tr ' /' '__').up"
  rm -f "$up_marker"
  DOCKER_STUB_LOG="$log" DOCKER_STUB_UP_MARKER="$up_marker" \
    PATH="$STUB_BIN:$PATH" "$@" > "$log.out" 2>&1
  local rc=$?
  local ok=1
  if [[ "$want_up" == "yes" ]]; then
    [[ $rc -eq 0 && -f "$up_marker" ]] || ok=0
  else
    [[ $rc -ne 0 ]] || ok=0
    # 失败用例还必须**没有**跑到 up
    [[ -f "$up_marker" ]] && ok=0
  fi
  if [[ $ok -eq 1 && -n "$want_msg" ]]; then
    grep -qi "$want_msg" "$log.out" || ok=0
  fi
  if [[ $ok -eq 1 ]]; then
    PASS=$((PASS + 1)); echo "PASS  $name"
  else
    FAIL=$((FAIL + 1)); echo "FAIL  $name (rc=$rc, up_marker=$([[ -f $up_marker ]] && echo yes || echo no))"
    sed 's/^/      | /' "$log.out" | head -6
  fi
}

for UNIT in docker-deploy docker-deploy-full; do
  # ── Bash：start.sh ────────────────────────────────────────────────────────
  d="$(make_sandbox "$UNIT" bash "$GOOD_SEED")"; patch_env "$d" DATABASE_URL UNSET
  run_case "$UNIT/sh required-env-unset" no "env var DATABASE_URL" \
    bash "$d/start.sh"
  d="$(make_sandbox "$UNIT" bash "$GOOD_SEED")"; patch_env "$d" DATABASE_URL ""
  run_case "$UNIT/sh required-env-empty" no "env var DATABASE_URL" \
    bash "$d/start.sh"
  d="$(make_sandbox "$UNIT" bash "$GOOD_SEED")"; patch_env "$d" IAM_DEV_BT __SET_BY_OPS__
  run_case "$UNIT/sh ops-placeholder" no "__SET_BY_OPS__" \
    bash "$d/start.sh"
  d="$(make_sandbox "$UNIT" bash "$GOOD_SEED")"
  run_case "$UNIT/sh legacy-csv-nonempty" no "no longer read" \
    env SERVICE_BOOTSTRAP_TOKENS=a,b bash "$d/start.sh"
  d="$(make_sandbox "$UNIT" bash "$GOOD_SEED")"
  run_case "$UNIT/sh legacy-csv-empty-passes" yes "" \
    env SERVICE_BOOTSTRAP_TOKENS= bash "$d/start.sh"
  d="$(make_sandbox "$UNIT" bash '')"
  run_case "$UNIT/sh seed-missing" no "seed file missing" \
    bash "$d/start.sh"
  d="$(make_sandbox "$UNIT" bash "$PLACEHOLDER_SEED")"
  run_case "$UNIT/sh seed-placeholder" no "placeholder" \
    bash "$d/start.sh"
  d="$(make_sandbox "$UNIT" bash "$SHARED_SEED")"
  run_case "$UNIT/sh seed-shared-token" no "sharing one token" \
    bash "$d/start.sh"
  d="$(make_sandbox "$UNIT" bash "$GOOD_SEED")"
  run_case "$UNIT/sh happy-path-reaches-up" yes "" \
    bash "$d/start.sh"

  # ── PowerShell：start.ps1 ────────────────────────────────────────────────
  d="$(make_sandbox "$UNIT" ps1 "$GOOD_SEED")"; patch_env "$d" DATABASE_URL UNSET
  run_case "$UNIT/ps1 required-env-unset" no "env var DATABASE_URL" \
    powershell -NoProfile -ExecutionPolicy Bypass -Command "& '$(cygpath -w "$d/start.ps1")'"
  d="$(make_sandbox "$UNIT" ps1 "$GOOD_SEED")"; patch_env "$d" DATABASE_URL ""
  run_case "$UNIT/ps1 required-env-empty" no "env var DATABASE_URL" \
    powershell -NoProfile -ExecutionPolicy Bypass -Command "& '$(cygpath -w "$d/start.ps1")'"
  d="$(make_sandbox "$UNIT" ps1 "$GOOD_SEED")"; patch_env "$d" IAM_DEV_BT __SET_BY_OPS__
  run_case "$UNIT/ps1 ops-placeholder" no "__SET_BY_OPS__" \
    powershell -NoProfile -ExecutionPolicy Bypass -Command "& '$(cygpath -w "$d/start.ps1")'"
  d="$(make_sandbox "$UNIT" ps1 "$GOOD_SEED")"
  run_case "$UNIT/ps1 legacy-csv-nonempty" no "no longer read" \
    powershell -NoProfile -ExecutionPolicy Bypass -Command "\$env:SERVICE_BOOTSTRAP_TOKENS='a,b'; & '$(cygpath -w "$d/start.ps1")'"
  d="$(make_sandbox "$UNIT" ps1 "$GOOD_SEED")"
  run_case "$UNIT/ps1 legacy-csv-empty-passes" yes "" \
    powershell -NoProfile -ExecutionPolicy Bypass -Command "\$env:SERVICE_BOOTSTRAP_TOKENS=''; & '$(cygpath -w "$d/start.ps1")'"
  d="$(make_sandbox "$UNIT" ps1 "$PLACEHOLDER_SEED")"
  run_case "$UNIT/ps1 seed-placeholder" no "placeholder" \
    powershell -NoProfile -ExecutionPolicy Bypass -Command "& '$(cygpath -w "$d/start.ps1")'"
  d="$(make_sandbox "$UNIT" ps1 "$SHARED_SEED")"
  run_case "$UNIT/ps1 seed-shared-token" no "sharing one token" \
    powershell -NoProfile -ExecutionPolicy Bypass -Command "& '$(cygpath -w "$d/start.ps1")'"
  d="$(make_sandbox "$UNIT" ps1 "$GOOD_SEED")"
  run_case "$UNIT/ps1 happy-path-reaches-up" yes "" \
    powershell -NoProfile -ExecutionPolicy Bypass -Command "& '$(cygpath -w "$d/start.ps1")'"
done

echo
echo "passed: $PASS, failed: $FAIL"
[[ $FAIL -eq 0 ]]
