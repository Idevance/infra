'use strict';

// image-env.js —— 部署单元镜像钉版（.image.env）的生成与解析
//
// 单一实现，供两处复用：
//   - packages/cli/commands/release.js（coder release images 推完自动更新）
//   - scripts/update-image-env.js（独立脚本入口 + registry 探测）
//
// .image.env 是「本系统自建镜像」的唯一真相源：compose 的 image: 只写变量名
// （${IMAGE_FILE_SERVICE}），具体镜像名与 tag 全在这里。设计见
// docs/superpowers/specs/2026-11-09-image-env-driven-deploy-design.md。

const fs = require('node:fs');
const path = require('node:path');

const ENV_FILE = '.image.env';

// ── 服务 → 镜像映射 ──────────────────────────────────────────────────────────
// env   : .image.env 里的变量名（compose 的 image: 引用它）
// image : registry 里的镜像名（≠ compose service 名时在此显式映射）
// dir   : services/ 下的目录名（版本号从 <dir>/Cargo.toml 读）
// db    : 是否带 DB（业务服务镜像默认同时内置 MySQL + PostgreSQL 驱动，tag 统一无后缀）
// shared: 复用别的服务镜像（outbox publisher 与主服务同镜像，不单列变量）
const SERVICES = [
  { env: 'IMAGE_API_GATEWAY', image: 'api-gateway', dir: 'api-gateway', db: false },
  { env: 'IMAGE_TOKEN_SERVICE', image: 'token-service', dir: 'token-service', db: true },
  { env: 'IMAGE_IAM_SERVICE', image: 'iam-service', dir: 'iam-service', db: true },
  { env: 'IMAGE_NOTIFICATION_SERVICE', image: 'notification-service', dir: 'notification-service', db: true },
  { env: 'IMAGE_FILE_SERVICE', image: 'file-service', dir: 'file-service', db: true },
  { env: 'IMAGE_AUDIT_SERVICE', image: 'audit-service', dir: 'audit-service', db: true },
  { env: 'IMAGE_PRUE_BACKEND', image: 'prue-admin-backend', dir: 'prue_backend', db: true },
];

// 无独立镜像、但与主服务同版本发布的服务目录（参与版本一致性校验）。
const SHARED_DIRS = [
  { dir: 'iam-outbox-publisher', image: 'iam-service' },
];

// ── 基础镜像（full 部署单元用）────────────────────────────────────────────────
// 版本与平台版本**无关**（postgres:16 不跟 1.7.0 走），因此由 .image.env 的
// 「基础镜像」段独立维护：首次生成写默认值，之后手工升级某一行会被原样保留。
// env: .image.env 里的变量名；ref: 默认整名引用。
// 默认走内网 official 源（与 infrastructure/infra-postgres/.env 一致）；
// alertmanager 内网不同步，保留官方 quay.io 路径。
const BASE_IMAGES = [
  { env: 'IMAGE_CONSUL', ref: 'zhcoder-docker-registry.com:8000/official/hashicorp/consul:2.0.1' },
  { env: 'IMAGE_REDIS', ref: 'zhcoder-docker-registry.com:8000/official/redis:7-alpine' },
  { env: 'IMAGE_RABBITMQ', ref: 'zhcoder-docker-registry.com:8000/official/rabbitmq:3.13-management-alpine' },
  { env: 'IMAGE_POSTGRES', ref: 'zhcoder-docker-registry.com:8000/official/postgres:16' },
  { env: 'IMAGE_PROMETHEUS', ref: 'zhcoder-docker-registry.com:8000/official/prom/prometheus:v2.51.0' },
  { env: 'IMAGE_ALERTMANAGER', ref: 'quay.io/prometheus/alertmanager:v0.27.0' },
  { env: 'IMAGE_GRAFANA', ref: 'zhcoder-docker-registry.com:8000/official/grafana/grafana:10.4.0' },
  { env: 'IMAGE_CONSUL_TEMPLATE', ref: 'zhcoder-docker-registry.com:8000/official/hashicorp/consul-template:0.32.0' },
  { env: 'IMAGE_OTEL_COLLECTOR', ref: 'zhcoder-docker-registry.com:8000/official/otel/opentelemetry-collector-contrib:0.96.0' },
  { env: 'IMAGE_JAEGER', ref: 'zhcoder-docker-registry.com:8000/official/jaegertracing/all-in-one:1.55' },
  { env: 'IMAGE_LOKI', ref: 'zhcoder-docker-registry.com:8000/official/grafana/loki:3.3.2' },
  { env: 'IMAGE_PROMTAIL', ref: 'zhcoder-docker-registry.com:8000/official/grafana/promtail:3.3.2' },
  { env: 'IMAGE_NGINX', ref: 'zhcoder-docker-registry.com:8000/official/nginx:1.27-alpine' },
];

// 部署单元清单（examples/ 下，各自一份 .image.env）
//   base: 该单元是否包含 infra/observability（决定要不要输出基础镜像段）
const DEPLOY_UNITS = [
  { dir: path.join('examples', 'docker-deploy'), base: false },
  { dir: path.join('examples', 'docker-deploy-full'), base: true },
];

const DEFAULT_REGISTRY = 'zhcoder-docker-registry.com:8000';
const DEFAULT_REPO = 'micro-server';

// ── 版本号归一 ───────────────────────────────────────────────────────────────
// CI 推送时用 ${CI_COMMIT_TAG#v} 剥掉 v，registry 里没有 v 前缀的 tag。
function normalizeVersion(v) {
  return String(v || '').trim().replace(/^v/, '');
}

function validateVersion(v) {
  return /^[a-zA-Z0-9][a-zA-Z0-9._-]*$/.test(v);
}

// ── 生成 .image.env 内容 ─────────────────────────────────────────────────────
// includeBase: 是否追加「基础镜像」段（full 部署单元需要；services-only 不需要）
// existingRaw: 现文件内容 —— 用它的基础镜像段现值覆盖默认值，使手工升级
//              （如 postgres:16 → 17）在下次发布时不被覆盖
function buildImageEnv({
  version,
  registry = DEFAULT_REGISTRY,
  repo = DEFAULT_REPO,
  includeBase = false,
  existingRaw = '',
}) {
  const ver = normalizeVersion(version);
  if (!validateVersion(ver)) throw new Error(`invalid version: ${version}`);

  const gateway = SERVICES.find((s) => !s.db);
  const dbs = SERVICES.filter((s) => s.db);

  const lines = [];
  lines.push('# .image.env —— 部署单元镜像引用（发布即固化）');
  lines.push('# ─────────────────────────────────────────────────────────────────────────────');
  lines.push('# 本文件是镜像引用的唯一真相源：各 docker-compose*.yml 的 image: 只写变量名');
  lines.push('# （${IMAGE_FILE_SERVICE} 等），具体镜像名与 tag 全在这里。');
  lines.push('#');
  lines.push('# 平台镜像段 —— 机器生成：由 `node scripts/update-image-env.js` 或');
  lines.push('# `coder release images` 重写；版本号来自根 Cargo.toml 的');
  lines.push('# [workspace.package].version（8 个 services/* 继承）。');
  if (includeBase) {
    lines.push('# 基础镜像段 —— 版本独立（不跟平台版本走）：首次写入默认值，之后手工');
    lines.push('# 升级某一行会被原样保留（换源 / 升 postgres 主版本都改这里）。');
  }
  lines.push('#');
  lines.push('# 部署时 start.sh 会加载本文件（.env 之后加载 → 镜像钉版为权威）。');
  lines.push('# 缺任何一条变量，compose 会在启动前直接报错，不会静默拉错镜像。');
  lines.push('#');
  lines.push('# 变量名 = IMAGE_ + 大写服务名；取值 = <registry>/<repo>/<image-name>:<tag>');
  lines.push('#   - image-name 与 compose service 名不一定同名：prue_backend → prue-admin-backend');
  lines.push('#   - 业务服务镜像默认同时内置 MySQL + PostgreSQL 驱动，运行时通过 DB 配置切换，tag 统一无方言后缀');
  lines.push('# ─────────────────────────────────────────────────────────────────────────────');
  lines.push('');
  lines.push('# ── 平台镜像：网关 ──');
  lines.push(`${gateway.env}=${registry}/${repo}/${gateway.image}:${ver}`);
  lines.push('');
  lines.push('# ── 平台镜像：业务服务（统一镜像，内置 MySQL + PostgreSQL 驱动）──');
  for (const s of dbs) {
    lines.push(`${s.env}=${registry}/${repo}/${s.image}:${ver}`);
  }
  lines.push('');

  if (includeBase) {
    const current = parseImageEnv(existingRaw);
    lines.push('# ── 基础镜像：中间件（infra 片）──');
    for (const b of BASE_IMAGES.slice(0, 4)) {
      lines.push(`${b.env}=${current.get(b.env) || b.ref}`);
    }
    lines.push('');
    lines.push('# ── 基础镜像：可观测（observability 片 + --logs 可选日志栈）──');
    for (const b of BASE_IMAGES.slice(4)) {
      lines.push(`${b.env}=${current.get(b.env) || b.ref}`);
    }
    lines.push('');
  }
  return lines.join('\n');
}

// 解析 .image.env 内容 → Map<变量名, 镜像引用>
function parseImageEnv(raw) {
  const vars = new Map();
  for (const line of String(raw || '').split('\n')) {
    const m = line.match(/^(IMAGE_[A-Z_]+)=(.*)$/);
    if (m) vars.set(m[1], m[2]);
  }
  return vars;
}

// 从 .image.env 反推版本（兼容解析遗留 -pg 后缀，但新文件均无后缀）
function deriveVersion(source) {
  let raw = source;
  if (typeof source === 'string' && fs.existsSync(source)) raw = fs.readFileSync(source, 'utf8');
  if (typeof raw !== 'string') return null;
  const vars = parseImageEnv(raw);
  const gateway = vars.get('IMAGE_API_GATEWAY');
  const token = vars.get('IMAGE_TOKEN_SERVICE');
  if (!gateway || !token) return null;
  const gatewayTag = gateway.split(':').pop();
  const tokenTag = token.split(':').pop();
  if (!gatewayTag || !tokenTag) return null;
  const version = tokenTag.endsWith('-pg') ? tokenTag.slice(0, -'-pg'.length) : tokenTag;
  return { version };
}

// 期望的镜像引用清单（compose 展开后应与此一致）
function imageRefs({ version, registry = DEFAULT_REGISTRY, repo = DEFAULT_REPO }) {
  const ver = normalizeVersion(version);
  return SERVICES.map((s) => ({
    env: s.env,
    repo,
    image: s.image,
    tag: ver,
    ref: `${registry}/${repo}/${s.image}:${ver}`,
  }));
}

// 写 .image.env（原子写：先写临时文件再 rename）
function writeImageEnv(file, content) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const tmp = `${file}.tmp`;
  fs.writeFileSync(tmp, content, 'utf8');
  fs.renameSync(tmp, file);
  return file;
}

module.exports = {
  ENV_FILE,
  SERVICES,
  SHARED_DIRS,
  BASE_IMAGES,
  DEPLOY_UNITS,
  DEFAULT_REGISTRY,
  DEFAULT_REPO,
  normalizeVersion,
  validateVersion,
  buildImageEnv,
  parseImageEnv,
  deriveVersion,
  imageRefs,
  writeImageEnv,
};
