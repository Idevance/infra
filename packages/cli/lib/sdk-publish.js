'use strict';

// sdk-publish.js —— 发布各类 SDK（Rust crates / npm TS 包 / Java SDK）
//
// 三个生态各自独立版本线（用户裁决：不跟平台镜像版本绑定）：
//   rust  : libs/*（17）→ sdk/rust/*（7）发内部 Kellnr，按依赖拓扑排序
//   npm   : packages/@digua/* + sdk/*-services 发内部 npm Registry
//           （http://192.168.2.12:14873/，AGENTS.md「npm 包发布规则」）
//   java  : sdk/java 多模块发 Maven（mvn deploy）
//
// ⚠️ 发布目标安全守则：registry 必须显式且非空才允许发布/dry-run。
// 禁止任何隐式回退到 crates.io / npmjs.org / Docker Hub 等公开 registry。
//
// Rust 的关键约束（实战验证过，勿简化）：
//   1. 发布时把 `path = "../x"` 依赖临时改写成 `version + registry`，
//      否则 cargo 无法在被依赖方尚未上 registry 时解析依赖；
//   2. 依赖方必须排在被依赖方之后（否则 registry 上还没有该版本）；
//   3. **无论成败**都要把 Cargo.toml + Cargo.lock 复原（finally）；
//   4. 目标版本已存在 → 视为跳过而非失败（支持断点续发）。

const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const { GuardError, ExternalError } = require('./errors.js');
const { readWorkspaceVersion } = require('./service-versions.js');

// ── Rust 发布拓扑 ────────────────────────────────────────────────────────────
// ⚠️ 依赖方必须排在被依赖方之后。common-db 必须在 common-event / common 之前
// （它们依赖它）—— 顺序错了 cargo publish 会报 "failed to select a version"。
const LIBS_ORDER = [
  // common-consul 无内部 digua 依赖，放最前（v1.8.1 发现漏发：ai-pm 消费它）
  'common-consul',
  'common-error',
  'common-health',
  'common-jwt',
  'common-ratelimit',
  'common-telemetry',
  'common-cache',
  'common-config',
  'common-crypto',
  'common-http',
  'common-log',
  'common-telemetry-axum',
  'common-validator',
  'jwt-ctx',
  'authz',
  'common-db',
  'common',
  'common-event',
];

const SDKS_ORDER = [
  'digua-http-client',
  'audit-service-sdk',
  'file-service-sdk',
  'iam-service-sdk',
  'notification-service-sdk',
  'token-service-sdk',
];

function dirToPackage(dir) {
  switch (dir) {
    case 'authz': return 'digua_authz';
    case 'jwt-ctx': return 'digua_jwt_ctx';
    case 'common': return 'digua_common';
    default: return 'digua_' + dir.replaceAll('-', '_');
  }
}

function escapeRegex(s) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

// `pkg = { path = "../dir" }`（含额外字段）→ `pkg = { version = "<v>", registry = "<registry>", ... }`
function rewritePathDeps(tomlText, { crateVersions, registry = 'kellnr', toPkgName = dirToPackage, pkgNames = null } = {}) {
  let content = tomlText;
  const nameOf = (dir) => pkgNames?.[dir] ?? toPkgName(dir);

  for (const [dir, version] of Object.entries(crateVersions ?? {})) {
    const pkgName = nameOf(dir);

    // path 依赖可能自带 version 字段（版本 bump 后 `path + version` 是本仓标准写法）。
    // 先剥掉它，让下面的整体替换不产生重复 version 键（TOML 重复键会直接让 cargo 拒解）。
    // 兼容 `{ path, version }` 与 `{ path, <其他字段>, version }` 两种排布；version 在
    // path 之前的写法本仓不存在，若出现由 preflight 的 cargo metadata 解析报错兜底。
    const stripVersionRe = new RegExp(
      `(\\{\\s*path\\s*=\\s*"\\.\\./${escapeRegex(dir)}"[^}]*?),\\s*version\\s*=\\s*"[^"]*"`,
      'g',
    );
    content = content.replace(stripVersionRe, '$1');

    const patternA = `${pkgName} = { path = "../${dir}" }`;
    const replacementA = registry
      ? `${pkgName} = { version = "${version}", registry = "${registry}" }`
      : `${pkgName} = { version = "${version}" }`;
    if (content.includes(patternA)) {
      content = content.split(patternA).join(replacementA);
      continue;
    }

    const reB = new RegExp(
      `${escapeRegex(pkgName)}\\s*=\\s*\\{\\s*path\\s*=\\s*"\\.\\./${escapeRegex(dir)}"\\s*,\\s*`,
    );
    const replacementB = registry
      ? `${pkgName} = { version = "${version}", registry = "${registry}", `
      : `${pkgName} = { version = "${version}", `;
    if (reB.test(content)) content = content.replace(reB, replacementB);
  }
  return content;
}

// 指到仓内其他 crate 的 path 依赖（目录名）
function internalPathDeps(tomlText, allDirs, toPkgName = dirToPackage, selfDir = null) {
  const deps = [];
  for (const dir of allDirs) {
    if (dir === selfDir) continue;
    const name = toPkgName(dir);
    const re = new RegExp(`^${escapeRegex(name)}\\s*=\\s*\\{[^}]*path\\s*=\\s*"\\.\\./${escapeRegex(dir)}"`, 'm');
    if (re.test(tomlText)) deps.push(dir);
  }
  return deps;
}

// 发布序必须尊重依赖方向：依赖方排在被依赖方之后
function assertOrderRespectsDeps(dirs, fsMod = fs) {
  const seen = new Set();
  for (const { dir, family, base } of dirs) {
    if (family !== 'libs') continue;
    let text;
    try {
      text = fsMod.readFileSync(path.join(base, dir, 'Cargo.toml'), 'utf-8');
    } catch {
      continue; // 缺失由 preflight 报
    }
    for (const dep of internalPathDeps(text, LIBS_ORDER, dirToPackage, dir)) {
      if (!seen.has(dep)) {
        throw new GuardError(
          'CRATE_ORDER_VIOLATION',
          `publish order: ${dir} depends on ${dep}, but ${dep} is published later — ` +
            'the dependency version would not exist on the registry yet',
          { dir, dep, order: dirs.map((d) => d.dir) },
        );
      }
    }
    seen.add(dir);
  }
}

// 从 manifest 读 package name + version（支持 version.workspace = true）
function readCrateManifest(root, base, dir) {
  const file = path.join(root, base, dir, 'Cargo.toml');
  if (!fs.existsSync(file)) throw new GuardError('CRATE_TOML_MISSING', `${base}/${dir}/Cargo.toml not found`, { dir });
  const text = fs.readFileSync(file, 'utf-8');

  const name = /^name\s*=\s*"([^"]+)"/m.exec(text)?.[1] ?? null;
  let version = /^version\s*=\s*"([^"]+)"/m.exec(text)?.[1] ?? null;
  if (!version && /^version\.workspace\s*=\s*true/m.test(text)) version = readWorkspaceVersion(root);
  if (!version) throw new GuardError('CRATE_VERSION_MISSING', `${base}/${dir} has no resolvable version`, { dir });

  for (const field of ['description', 'license']) {
    if (!new RegExp(`^${field}\\s*=`, 'm').test(text)) {
      throw new GuardError('CRATE_FIELD_MISSING', `${dir} missing '${field}' in Cargo.toml — required by the registry`, { dir });
    }
  }
  return { name, version, text };
}

function cargoPublishArgs(pkgName, registry, dryRun) {
  if (!registry) {
    // 禁止隐式回退到 cargo 默认 registry（crates.io）——目标不明确就拒绝发布。
    throw new GuardError(
      'RUST_REGISTRY_UNSET',
      'publish target registry is not set — refusing to run cargo publish (would default to crates.io). ' +
        'Set [sdk].rust_registry in release.toml (e.g. "kellnr"), or pass --registry crates.io explicitly.',
    );
  }
  if (registry === 'crates.io') {
    // 显式公网发布（用户裁决 2026-11-29：GitHub Actions 发公网）：crates.io 是
    // cargo 的默认 registry，发布时**不得**带 --registry 参数（带别名参数反而
    // 会按私有 registry 语义解析并失败），依赖改写也不写 registry 字段。
    const args = ['publish', '-p', pkgName, '--no-verify', '--allow-dirty'];
    if (dryRun) args.push('--dry-run');
    return args;
  }
  const args = ['publish', '-p', pkgName, '--no-verify', '--allow-dirty', '--registry', registry];
  if (dryRun) args.push('--dry-run');
  return args;
}

// 依赖改写用的 registry 字段：crates.io 上的依赖写裸 version（带 registry =
// "crates.io" 反而无效——crates.io 不是可命名的别名 registry）。
function depRegistryFor(registry) {
  return registry === 'crates.io' ? null : registry;
}

// 发布 Rust crates。targets: all | libs | sdks
function publishRust({
  root,
  registry,
  targets = 'all',
  dryRun = false,
  exec = (file, args, opts) => spawnSync(file, args, { ...opts, encoding: 'utf-8', maxBuffer: 10 * 1024 * 1024 }),
  out = { log: console.log, warn: console.warn },
  fs: nodeFs = fs,
} = {}) {
  if (!registry) {
    throw new GuardError(
      'RUST_REGISTRY_UNSET',
      'publish target registry is not set — refusing to publish (implicit crates.io fallback is forbidden). ' +
        'Set [sdk].rust_registry in release.toml (e.g. "kellnr"), or pass --registry crates.io explicitly.',
    );
  }
  const depRegistry = depRegistryFor(registry);
  const sequences = targets === 'libs' ? { libs: LIBS_ORDER }
    : targets === 'sdks' ? { sdks: SDKS_ORDER }
    : { libs: LIBS_ORDER, sdks: SDKS_ORDER };

  const dirs = [];
  for (const [family, order] of Object.entries(sequences)) {
    for (const dir of order) {
      dirs.push({ dir, family, base: family === 'libs' ? 'libs' : path.join('sdk', 'rust') });
    }
  }

  // Preflight：读真实包名与版本（目录名 ≠ 包名；版本各 crate 独立）
  const pkgNames = {};
  const crateVersions = {};
  for (const { dir, base } of dirs) {
    const m = readCrateManifest(root, base, dir);
    pkgNames[dir] = m.name;
    crateVersions[dir] = m.version;
  }
  assertOrderRespectsDeps(dirs.map(({ dir, family, base }) => ({ dir, family, base: path.join(root, base) })), nodeFs);

  const plan = dirs.map(({ dir, family }) => `${dir} (${family}) → ${pkgNames[dir]}@${crateVersions[dir]}`);
  if (dryRun) {
    const target = registry === 'crates.io' ? 'crates.io（公网默认 registry）' : registry;
    out.log(`[sdk:rust] dry-run plan (registry=${target}):`);
    for (const line of plan) out.log(`  - ${line}`);
    return { published: [], skipped: [], plan, dryRun: true };
  }

  // Cargo.lock 快照必须在任何 exec 之前取（探活之后的写入会污染快照）。
  // 发布时 path 依赖被临时改成 registry 依赖，cargo 会把「双来源条目」写进 lock。
  const lockPath = path.join(root, 'Cargo.lock');
  let lockOriginal = null;
  try { lockOriginal = nodeFs.readFileSync(lockPath, 'utf-8'); } catch { lockOriginal = null; }

  const res = exec('cargo', ['--version'], { stdio: 'ignore' });
  if (res.error) throw new GuardError('RUST_CARGO_MISSING', "'cargo' not found on PATH");

  const originals = new Map();
  const published = [];
  const skipped = [];

  try {
    for (const { dir, family, base } of dirs) {
      const tomlPath = path.join(root, base, dir, 'Cargo.toml');
      const before = nodeFs.readFileSync(tomlPath, 'utf-8');
      const after = rewritePathDeps(before, { crateVersions, registry: depRegistry, pkgNames });
      if (after !== before && !originals.has(tomlPath)) originals.set(tomlPath, before);
      if (after !== before) nodeFs.writeFileSync(tomlPath, after, 'utf-8');

      const pkgName = pkgNames[dir];
      const version = crateVersions[dir];
      out.log(`[sdk:rust] publishing ${dir} (${pkgName}@${version})`);
      const result = exec('cargo', cargoPublishArgs(pkgName, registry, false), { cwd: path.join(root, base) });
      if ((result.status ?? 1) !== 0) {
        const stderr = String(result.stderr || '');
        // 断点续发：该版本已在此 registry 上（半途失败的发布序列重跑时必现）
        if (/already exists|already uploaded|is already present/i.test(stderr)) {
          out.warn(`[sdk:rust] ${pkgName} ${version} 已在 registry（跳过）`);
          skipped.push({ name: pkgName, version, reason: 'already exists' });
          continue;
        }
        throw new ExternalError(`cargo publish failed for ${dir}`, {
          dir,
          stderr: stderr.split('\n').slice(0, 5).join('\n'),
        });
      }
      published.push({ name: pkgName, version });
    }
    return { published, skipped, plan };
  } finally {
    for (const [tomlPath, text] of originals) nodeFs.writeFileSync(tomlPath, text, 'utf-8');
    if (lockOriginal !== null) {
      try { nodeFs.writeFileSync(lockPath, lockOriginal, 'utf-8'); } catch { /* 不掩盖真正的发布错误 */ }
    }
  }
}

// ── npm 发布 ────────────────────────────────────────────────────────────────
// 顺序：contracts → http → 各 svc SDK（SDK 的构建产物内联依赖，包间无 deps 约束）
const NPM_PACKAGES = [
  { dir: 'packages/contracts', name: '@digua/contracts', needsBuild: true },
  { dir: 'packages/http', name: '@digua/http', needsBuild: true },
  // 全部使用 @digua/ scope：未加 scope 的 file-services / notification-services
  // 在 npmjs.org 已被他人占用，无法发布；统一 scope 也便于 org 权限管理。
  { dir: 'sdk/iam-services', name: '@digua/iam-services', needsBuild: true },
  { dir: 'sdk/audit-services', name: '@digua/audit-services', needsBuild: true },
  { dir: 'sdk/file-services', name: '@digua/file-services', needsBuild: true },
  { dir: 'sdk/notification-services', name: '@digua/notification-services', needsBuild: true },
  { dir: 'sdk/prue-services', name: '@digua/prue-services', needsBuild: true },
];

// Windows 上 pnpm 是 .cmd shim，spawnSync 不带 shell 解析不到
const IS_WIN = process.platform === 'win32';

function publishNpm({
  root,
  registry,
  dryRun = false,
  exec = (file, args, opts) => spawnSync(file, args, { ...opts, encoding: 'utf-8' }),
  out = { log: console.log, warn: console.warn },
} = {}) {
  if (!registry) {
    throw new GuardError(
      'NPM_REGISTRY_UNSET',
      'publish target registry is not set — refusing to publish (implicit public registry fallback is forbidden). ' +
        'Set [sdk].npm_registry in release.toml (e.g. "http://192.168.2.12:14873/").',
    );
  }

  const plan = NPM_PACKAGES.map((p) => {
    const pkg = JSON.parse(fs.readFileSync(path.join(root, p.dir, 'package.json'), 'utf8'));
    return { ...p, version: pkg.version, private: pkg.private === true };
  });

  if (dryRun) {
    out.log(`[sdk:npm] dry-run plan (registry=${registry}):`);
    for (const p of plan) out.log(`  - ${p.name}@${p.version}${p.private ? '（private，跳过）' : ''}`);
    return { published: [], skipped: [], plan, dryRun: true };
  }

  const published = [];
  const skipped = [];
  for (const p of plan) {
    if (p.private) { skipped.push({ name: p.name, reason: 'private' }); continue; }

    if (p.needsBuild) {
      out.log(`[sdk:npm] build ${p.name}`);
      const b = exec('pnpm', ['--filter', p.name, 'run', 'build'], { cwd: root, shell: IS_WIN });
      if ((b.status ?? 1) !== 0) throw new ExternalError(`pnpm build failed for ${p.name}`, { name: p.name });
    }

    const args = ['--filter', p.name, 'publish', '--no-git-checks', '--access', 'public', '--registry', registry];
    out.log(`[sdk:npm] publishing ${p.name}@${p.version}`);
    const r = exec('pnpm', args, { cwd: root, shell: IS_WIN });
    if ((r.status ?? 1) !== 0) {
      const stderr = String(r.stderr || '');
      if (/previously published|EPUBLISHCONFLICT|cannot publish over/i.test(stderr)) {
        out.warn(`[sdk:npm] ${p.name}@${p.version} 已存在（跳过）`);
        skipped.push({ name: p.name, version: p.version, reason: 'already published' });
        continue;
      }
      throw new ExternalError(`pnpm publish failed for ${p.name}`, {
        name: p.name,
        stderr: stderr.split('\n').slice(0, 5).join('\n'),
      });
    }
    published.push({ name: p.name, version: p.version });
  }
  return { published, skipped, plan };
}

// ── Java 发布 ───────────────────────────────────────────────────────────────
// 仓库 URL 与快照路由的单一真相源是 pom 的 `reposilite-publishing` profile
// （<distributionManagement> → http://192.168.2.12:18181/releases|snapshots）。
// release / snapshot 由 pom <version> 后缀自动路由，CLI 不拼 URL、不传
// altDeploymentRepository（87d1a86c 曾把 repositoryId 误当 URL 传入，已回退）。
// 认证：~/.m2/settings.xml 需含 id=reposilite-repository-releases /
// reposilite-repository-snapshots 的 <server>。
function publishMaven({
  root,
  dryRun = false,
  exec = (file, args, opts) => spawnSync(file, args, { ...opts, encoding: 'utf-8' }),
  out = { log: console.log, warn: console.warn },
} = {}) {
  const pom = path.join(root, 'sdk', 'java', 'pom.xml');
  if (!fs.existsSync(pom)) throw new GuardError('MAVEN_POM_MISSING', `sdk/java/pom.xml not found（Java SDK 可能未初始化）`);
  const version = /<version>([^<]+)<\/version>/.exec(fs.readFileSync(pom, 'utf8'))?.[1] ?? 'unknown';

  const plan = [`sdk/java → ${version}（reposilite-publishing profile）`];
  if (dryRun) {
    out.log(`[sdk:java] dry-run plan: ${plan[0]}`);
    return { published: [], skipped: [], plan, dryRun: true };
  }

  out.log(`[sdk:java] mvn deploy ${version}`);
  const r = exec('mvn', ['-f', pom, '-Preposilite-publishing', 'deploy', '-DskipTests'], { cwd: root, shell: IS_WIN });
  if ((r.status ?? 1) !== 0) {
    // Maven 的构建/部署错误（含 401 等）走 stdout 的 [ERROR] 行，stderr 常为空，
    // 且真正的失败原因在 [ERROR] 块开头、尾部是样板行：优先取含错误特征的行。
    const interesting = (src) =>
      String(src || '')
        .split('\n')
        .filter((l) => /\[ERROR\]|Exception|Unauthorized|401|refused|Failed/i.test(l))
        .slice(0, 5);
    const reason = [...interesting(r.stderr), ...interesting(r.stdout)].filter(Boolean).join('\n');
    throw new ExternalError(`mvn deploy failed:\n${reason || '(no error detail captured)'}`);
  }
  return { published: [{ name: 'digua-sdk', version }], skipped: [], plan };
}

module.exports = {
  LIBS_ORDER,
  SDKS_ORDER,
  NPM_PACKAGES,
  dirToPackage,
  rewritePathDeps,
  internalPathDeps,
  assertOrderRespectsDeps,
  readCrateManifest,
  cargoPublishArgs,
  depRegistryFor,
  publishRust,
  publishNpm,
  publishMaven,
};
