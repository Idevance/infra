'use strict';

// release.test.js —— 发布链路的不变量
//
// 守三件事：
//   1. 版本真相源唯一：services/*/Cargo.toml 继承 [workspace.package].version，
//      解析后 7 个服务一致（分裂 → VERSION_SPLIT 拒绝发布）
//   2. .image.env 的钉版 = 服务版本 + 方言后缀（部署单元不会拉到别的版本）
//   3. Rust 发布序尊重依赖方向，path 依赖改写/复原无残留

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const {
  sectionKeys,
  readWorkspaceVersion,
  readServiceVersions,
  publishedDirs,
} = require('../lib/service-versions.js');
const { cargoPublishArgs, rewritePathDeps, internalPathDeps, assertOrderRespectsDeps, publishRust, publishNpm, publishMaven, LIBS_ORDER, SDKS_ORDER, NPM_PACKAGES } = require('../lib/sdk-publish.js');
const { GuardError } = require('../lib/errors.js');
const { readReleaseConfig } = require('../lib/release-toml.js');
const imageEnv = require('../lib/image-env.js');

const REPO_ROOT = path.resolve(__dirname, '../../..');

// ── TOML 解析 ────────────────────────────────────────────────────────────────
test('sectionKeys 只取目标 section 的键，跳过数组/多行值', () => {
  const toml = [
    '[workspace]',
    'members = [',
    '  "a",',
    ']',
    'resolver = "2"',
    '',
    '[workspace.package]',
    'edition = "2021"',
    'version = "1.7.0"',
  ].join('\n');
  const ws = sectionKeys(toml, 'workspace.package');
  assert.equal(ws.get('version'), '1.7.0');
  assert.equal(ws.get('edition'), '2021');
  assert.equal(ws.get('members'), undefined);
});

test('sectionKeys 识别 version.workspace 这类带点的键', () => {
  const toml = ['[package]', 'name = "api_gateway"', 'version.workspace = true'].join('\n');
  const pkg = sectionKeys(toml, 'package');
  assert.equal(pkg.get('version.workspace'), 'true');
  assert.equal(pkg.get('name'), 'api_gateway');
});

// ── workspace 版本 ──────────────────────────────────────────────────────────
test('工作区声明了 [workspace.package].version', () => {
  const v = readWorkspaceVersion(REPO_ROOT);
  assert.ok(v, '根 Cargo.toml 必须有 [workspace.package].version');
  assert.match(v, /^\d+\.\d+\.\d+/);
});

test('7 个发布服务版本一致，且都继承 workspace（没有写死版本）', () => {
  const r = readServiceVersions(REPO_ROOT);
  assert.deepEqual(r.missing, [], '所有服务的 Cargo.toml 都应存在');
  assert.deepEqual(r.splits, [], '服务版本不应分裂');
  assert.ok(r.consistent, `版本应一致，实际 version=${r.version}`);
  assert.equal(r.version, readWorkspaceVersion(REPO_ROOT));
  assert.equal(r.services.length, publishedDirs().length);
  for (const s of r.services) {
    assert.ok(s.inherited, `${s.dir} 应使用 version.workspace = true`);
  }
});

test('版本分裂会被识别（模拟两个服务写死不同版本）', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'lmms-versplit-'));
  try {
    fs.writeFileSync(path.join(tmp, 'Cargo.toml'), '[workspace.package]\nversion = "2.0.0"\n');
    for (const dir of publishedDirs()) {
      const svcDir = path.join(tmp, 'services', dir);
      fs.mkdirSync(path.join(svcDir), { recursive: true });
      // 第一个服务写死 1.0.0，其余继承 2.0.0 → 应报 split
      const body = dir === publishedDirs()[0]
        ? '[package]\nname = "x"\nversion = "1.0.0"\n'
        : '[package]\nname = "x"\nversion.workspace = true\n';
      fs.writeFileSync(path.join(svcDir, 'Cargo.toml'), body);
    }

    const r = readServiceVersions(tmp);
    assert.equal(r.consistent, false);
    assert.equal(r.splits.length, 1);
    assert.equal(r.splits[0].dir, publishedDirs()[0]);
    assert.equal(r.splits[0].version, '1.0.0');
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

// ── 镜像钉版 ────────────────────────────────────────────────────────────────
test('每个部署单元的 .image.env 平台镜像段 = 服务版本（无方言后缀）', () => {
  const r = readServiceVersions(REPO_ROOT);
  const cfg = readReleaseConfig(REPO_ROOT);
  const refs = imageEnv.imageRefs({
    version: r.version,
    registry: cfg.registry,
    repo: cfg.repo,
  });
  for (const ref of refs) {
    assert.ok(ref.ref.endsWith(`:${r.version}`), `${ref.env} 应指向无后缀 ${r.version}: ${ref.ref}`);
  }
  // 两个部署单元的平台段必须逐字一致
  for (const unit of imageEnv.DEPLOY_UNITS) {
    const file = path.join(REPO_ROOT, unit.dir, imageEnv.ENV_FILE);
    const vars = imageEnv.parseImageEnv(fs.readFileSync(file, 'utf8'));
    for (const ref of refs) {
      assert.equal(vars.get(ref.env), ref.ref, `${unit.dir} 的 ${ref.env} 应等于 ${ref.ref}`);
    }
  }
});

test('全栈单元的 .image.env 含全部基础镜像变量', () => {
  const full = imageEnv.DEPLOY_UNITS.find((u) => u.base);
  assert.ok(full, '应有 base=true 的部署单元');
  const vars = imageEnv.parseImageEnv(
    fs.readFileSync(path.join(REPO_ROOT, full.dir, imageEnv.ENV_FILE), 'utf8')
  );
  for (const b of imageEnv.BASE_IMAGES) {
    assert.ok(vars.get(b.env), `${full.dir} 缺基础镜像 ${b.env}`);
    assert.match(vars.get(b.env), /:[^:\s]+$/, `${b.env} 必须带 tag`);
    assert.ok(!vars.get(b.env).endsWith(':latest'), `${b.env} 不得指向 :latest`);
  }
});

test('services-only 单元不写基础镜像变量（职责分离）', () => {
  const only = imageEnv.DEPLOY_UNITS.find((u) => !u.base);
  assert.ok(only);
  const vars = imageEnv.parseImageEnv(
    fs.readFileSync(path.join(REPO_ROOT, only.dir, imageEnv.ENV_FILE), 'utf8')
  );
  for (const b of imageEnv.BASE_IMAGES) {
    assert.equal(vars.get(b.env), undefined, `${only.dir} 不应声明基础镜像 ${b.env}`);
  }
});

test('基础镜像段手工改动在重新生成时被保留（升级 postgres 不被覆盖）', () => {
  const custom = 'IMAGE_CONSUL=registry.local/consul:9.9.9\nIMAGE_POSTGRES=registry.local/postgres:17\n';
  const out = imageEnv.buildImageEnv({ version: '1.0.0', includeBase: true, existingRaw: custom });
  assert.ok(out.includes('IMAGE_CONSUL=registry.local/consul:9.9.9'), '手工改的 consul 应保留');
  assert.ok(out.includes('IMAGE_POSTGRES=registry.local/postgres:17'), '手工升的 postgres 应保留');
  assert.ok(out.includes('IMAGE_REDIS=zhcoder-docker-registry.com:8000/official/redis:7-alpine'), '未改的用默认值');
});

test('compose 引用的 IMAGE_* 变量集合 == .image.env 声明的变量集合（遍历全部部署单元）', () => {
  for (const unit of imageEnv.DEPLOY_UNITS) {
    const dir = path.join(REPO_ROOT, unit.dir);
    const declared = new Set(
      fs.readFileSync(path.join(dir, imageEnv.ENV_FILE), 'utf8')
        .split('\n').map((l) => l.match(/^(IMAGE_[A-Z_]+)=/)?.[1]).filter(Boolean)
    );
    const used = new Set();
    for (const f of fs.readdirSync(dir).filter((n) => /^docker-compose.*\.ya?ml$/.test(n))) {
      const text = fs.readFileSync(path.join(dir, f), 'utf8');
      for (const m of text.matchAll(/image:\s*"\$\{(IMAGE_[A-Z_]+):\?/g)) used.add(m[1]);
    }
    assert.deepEqual([...used].sort(), [...declared].sort(), `${unit.dir}: compose ↔ .image.env 变量不一致`);
  }
});

// ── Rust 发布：path 依赖改写 ─────────────────────────────────────────────────
test('rewritePathDeps 把 path 依赖改成 version + registry', () => {
  const before = [
    'idevance_common_error = { path = "../common-error" }',
    'idevance_common_db = { path = "../common-db", features = ["postgres"] }',
  ].join('\n');
  const after = rewritePathDeps(before, {
    crateVersions: { 'common-error': '1.6.0', 'common-db': '1.7.0' },
    registry: 'kellnr',
    pkgNames: { 'common-error': 'idevance_common_error', 'common-db': 'idevance_common_db' },
  });
  assert.ok(after.includes('idevance_common_error = { version = "1.6.0", registry = "kellnr" }'));
  assert.ok(after.includes('idevance_common_db = { version = "1.7.0", registry = "kellnr", features = ["postgres"] }'));
  assert.ok(!after.includes('path ='));
});

test('cargoPublishArgs 拒绝空 registry（禁止隐式回退 crates.io）', () => {
  assert.throws(
    () => cargoPublishArgs('idevance_common_error', null, false),
    (err) => err.code === 'RUST_REGISTRY_UNSET',
  );
  assert.throws(
    () => cargoPublishArgs('idevance_common_error', '', false),
    (err) => err.code === 'RUST_REGISTRY_UNSET',
  );
  const args = cargoPublishArgs('idevance_common_error', 'kellnr', false);
  assert.ok(args.includes('publish'));
  assert.deepEqual(args.slice(-2), ['--registry', 'kellnr']);
  const dry = cargoPublishArgs('idevance_common_error', 'kellnr', true);
  assert.ok(dry.includes('--dry-run') && dry.includes('--registry'));
});

test('cargoPublishArgs 接受显式 crates.io（公网默认 registry，不带 --registry 参数）', () => {
  const { depRegistryFor } = require('../lib/sdk-publish.js');
  const args = cargoPublishArgs('idevance_common_error', 'crates.io', false);
  assert.ok(args.includes('publish') && args.includes('-p'));
  assert.ok(!args.includes('--registry'), 'crates.io 是默认 registry，不得带 --registry 参数');
  const dry = cargoPublishArgs('idevance_common_error', 'crates.io', true);
  assert.ok(dry.includes('--dry-run') && !dry.includes('--registry'));

  // 依赖改写跟随目标：crates.io 上写裸 version，不带 registry 字段
  assert.equal(depRegistryFor('crates.io'), null);
  assert.equal(depRegistryFor('kellnr'), 'kellnr');
});

test('rewritePathDeps supports the default crates.io registry without a private registry alias', () => {
  const before = 'idevance_common_error = { path = "../common-error" }';
  const after = rewritePathDeps(before, {
    crateVersions: { 'common-error': '1.6.0' },
    registry: null,
    pkgNames: { 'common-error': 'idevance_common_error' },
  });
  assert.equal(after, 'idevance_common_error = { version = "1.6.0" }');
  assert.ok(!after.includes('registry ='));
});

test('internalPathDeps 找出指向仓内 crate 的依赖，且排除自身', () => {
  const toml = [
    'idevance_common_error = { path = "../common-error" }',
    'idevance_common = { path = "../common" }',
    'serde = { version = "1" }',
  ].join('\n');
  const deps = internalPathDeps(toml, ['common-error', 'common', 'common-db'], (d) => `idevance_${d.replace(/-/g, '_')}`, 'common');
  assert.deepEqual(deps.sort(), ['common-error']);
});

test('发布序违反依赖方向时报 CRATE_ORDER_VIOLATION', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'lmms-order-'));
  try {
    const base = path.join(tmp, 'libs');
    // common-event 依赖 common-db，但顺序把 common-event 排在前面
    fs.mkdirSync(path.join(base, 'common-event'), { recursive: true });
    fs.mkdirSync(path.join(base, 'common-db'), { recursive: true });
    fs.writeFileSync(path.join(base, 'common-event', 'Cargo.toml'),
      'name = "idevance_common_event"\nidevance_common_db = { path = "../common-db" }\n');
    fs.writeFileSync(path.join(base, 'common-db', 'Cargo.toml'), 'name = "idevance_common_db"\n');

    assert.throws(
      () => assertOrderRespectsDeps([
        { dir: 'common-event', family: 'libs', base },
        { dir: 'common-db', family: 'libs', base },
      ]),
      /publish order/,
    );
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('LIBS_ORDER 里 common-db 排在依赖它的 crate 之前', () => {
  const idx = (n) => LIBS_ORDER.indexOf(n);
  assert.ok(idx('common-db') >= 0);
  for (const dependent of ['common', 'common-event']) {
    if (idx(dependent) >= 0) {
      assert.ok(idx('common-db') < idx(dependent), `common-db 必须排在 ${dependent} 之前`);
    }
  }
});

// ── 发布清单与仓库实际包结构一致 ─────────────────────────────────────────────
test('npm 发布清单排除内部包，且每个条目都是可公开发布的真实包', () => {
  const names = NPM_PACKAGES.map((p) => p.name);
  assert.ok(!names.includes('@idevance/cli'), '内部 @idevance/cli 不得进入公开发布清单');
  for (const p of NPM_PACKAGES) {
    const pkgPath = path.join(REPO_ROOT, p.dir, 'package.json');
    assert.ok(fs.existsSync(pkgPath), `${p.dir}/package.json 必须存在`);
    const pkg = JSON.parse(fs.readFileSync(pkgPath, 'utf8'));
    assert.equal(pkg.name, p.name, `${p.dir} 的 package name 与发布清单一致`);
    assert.notEqual(pkg.private, true, `${p.dir} 标记了 private，不能进入公开发布清单`);
  }
});

test('Rust 发布清单条目都有 description/license（crates.io 必填）', () => {
  const dirs = [
    ...LIBS_ORDER.map((d) => `libs/${d}`),
    ...SDKS_ORDER.map((d) => `sdk/rust/${d}`),
  ];
  for (const dir of dirs) {
    const tomlPath = path.join(REPO_ROOT, dir, 'Cargo.toml');
    assert.ok(fs.existsSync(tomlPath), `${dir}/Cargo.toml 必须存在`);
    const toml = fs.readFileSync(tomlPath, 'utf8');
    assert.match(toml, /^description\s*=/m, `${dir} 缺少 description`);
    assert.match(toml, /^license\s*=/m, `${dir} 缺少 license`);
  }
});

// ── npm 包名与许可证 ────────────────────────────────────────────────────────
test('所有公开 npm 包使用 @idevance/ scope（未加 scope 的名称在 npmjs 已被占用）', () => {
  for (const p of NPM_PACKAGES) {
    assert.match(p.name, /^@idevance\//, `${p.dir} 的包名 ${p.name} 必须使用 @idevance/ scope`);
  }
  const names = NPM_PACKAGES.map((p) => p.name);
  assert.equal(new Set(names).size, names.length, '发布清单不得有重复包名');
});

test('所有公开 npm 包声明 Apache-2.0，且 publishConfig 指向内部 npm Registry', () => {
  for (const p of NPM_PACKAGES) {
    const pkg = JSON.parse(fs.readFileSync(path.join(REPO_ROOT, p.dir, 'package.json'), 'utf8'));
    assert.equal(pkg.license, 'Apache-2.0', `${p.name} 的 license 必须是 Apache-2.0`);
    assert.equal(pkg.publishConfig?.registry, 'http://10.1.1.12:14873/', `${p.name} 必须发布到内部 npm Registry`);
  }
});

// ── Java 发布（release sdk java）──────────────────────────────────────────
// 87d1a86c 吸收旧 maven-publish.js 时把 repositoryId 误当 URL 拼进
// altDeploymentRepository（必然部署失败）——回归锁定：URL 真相源只在
// pom 的 reposilite-publishing profile，CLI 不再自己拼部署目标。
test('publishMaven 真实模式走 reposilite-publishing profile，不拼 altDeploymentRepository', () => {
  const calls = [];
  const r = publishMaven({
    root: REPO_ROOT,
    exec: (file, args) => { calls.push([file, args]); return { status: 0 }; },
    out: { log: () => {}, warn: () => {} },
  });
  assert.equal(calls.length, 1, '只应调用一次 mvn');
  const [file, args] = calls[0];
  assert.equal(file, 'mvn');
  assert.ok(args.includes('-Preposilite-publishing'), '必须激活 reposilite-publishing profile');
  assert.ok(args.includes('deploy') && args.includes('-DskipTests'));
  assert.ok(!args.join(' ').includes('altDeploymentRepository'), '不得拼 altDeploymentRepository');
  assert.match(r.published[0].version, /^\d+\.\d+\.\d+/, '版本取自 sdk/java/pom.xml');
});

test('publishMaven dry-run 只打计划，不执行 mvn', () => {
  const calls = [];
  const logs = [];
  const r = publishMaven({
    root: REPO_ROOT,
    dryRun: true,
    exec: (file, args) => { calls.push([file, args]); return { status: 0 }; },
    out: { log: (m) => logs.push(m), warn: () => {} },
  });
  assert.equal(calls.length, 0, 'dry-run 不得调用 mvn');
  assert.equal(r.dryRun, true);
  assert.ok(logs.join('\n').includes('reposilite-publishing'));
});

test('publishMaven pom 缺失报 MAVEN_POM_MISSING', () => {
  const emptyRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'sdk-java-missing-'));
  assert.throws(
    () => publishMaven({ root: emptyRoot }),
    (e) => e instanceof GuardError && e.code === 'MAVEN_POM_MISSING',
  );
});

test('publishMaven 失败时回显 mvn stdout 的 [ERROR] 行（401 等原因可见）', () => {
  // Maven 把构建/部署错误写到 stdout 而非 stderr，错误信息必须两者都采集。
  assert.throws(
    () =>
      publishMaven({
        root: REPO_ROOT,
        exec: () => ({ status: 1, stdout: '[ERROR] ... 401, reason phrase: Unauthorized (401)', stderr: '' }),
        out: { log: () => {}, warn: () => {} },
      }),
    (e) => /401.*Unauthorized/.test(e.message),
  );
});

test('仓库根存在 Apache-2.0 LICENSE', () => {
  const licensePath = path.join(REPO_ROOT, 'LICENSE');
  assert.ok(fs.existsSync(licensePath), '仓库根必须有 LICENSE');
  assert.match(fs.readFileSync(licensePath, 'utf8'), /Apache License\s+Version 2\.0/);
});

// ── 发布 workflow 触发与 tag 校验 ───────────────────────────────────────────
// 用户裁决（2026-11-29）：GitHub Actions 只发公网目标；内网只在发布机本地脚本发布。
test('public-release workflow 只由 PR（仅校验）与 v* tag（校验+公网发布）触发', () => {
  const wf = fs.readFileSync(path.join(REPO_ROOT, '.github', 'workflows', 'public-release.yml'), 'utf8');
  assert.match(wf, /^  pull_request:\n    branches: \[main\]/m, 'PR 触发用于 release 计划校验');
  assert.match(wf, /^  push:\n    tags:\n      - 'v\*'/m, 'tag 触发是唯一发布入口');
  assert.ok(!/workflow_dispatch/.test(wf), 'tag-only 裁决后不得保留手动 dispatch 入口');
});

test('public-release 的 tag 校验与公网发布 job 边界', () => {
  const wf = fs.readFileSync(path.join(REPO_ROOT, '.github', 'workflows', 'public-release.yml'), 'utf8');
  assert.match(wf, /\^v\[0-9\]\+\\\.\[0-9\]\+\\\.\[0-9\]\+\$/, '必须校验 vMAJOR.MINOR.PATCH 格式');
  assert.match(wf, /git merge-base --is-ancestor/, '必须校验 tag 的 commit 可从 main 到达');
  assert.match(wf, /CARGO_REGISTRY_TOKEN:\s*\$\{\{ secrets\.CRATES \}\}/, 'crates.io 凭据走 CARGO_REGISTRY_TOKEN + Secrets');
  assert.match(wf, /NODE_AUTH_TOKEN:\s*\$\{\{ secrets\.NPMPUBLISHKEY \}\}/, 'npm 凭据走 NODE_AUTH_TOKEN + Secrets');
  assert.match(wf, /password:\s*\$\{\{ secrets\.DOCKER_KEY \}\}/, 'Docker Hub 凭据走 Secrets');
  assert.match(wf, /environment: release-public/, '发布 job 必须挂在 release-public Environment 下');
  // 三个发布 job：只在 tag 事件运行（PR 永不发布）
  const jobGuards = wf.match(/^ {4}if: github\.event_name == 'push' && startsWith\(github\.ref, 'refs\/tags\/v'\)/gm) || [];
  assert.equal(jobGuards.length, 3, '三个发布 job 都必须限定 v* tag 事件');
  // 公网发布必须显式 override + 不碰内网钉版
  assert.match(wf, /release sdk rust --registry crates\.io/, 'Rust 公网发布必须显式 --registry crates.io');
  assert.match(wf, /release sdk npm --registry https:\/\/registry\.npmjs\.org\//, 'npm 公网发布必须显式 URL');
  assert.match(wf, /--no-pin/, '公网镜像发布必须 --no-pin（不得覆盖内网 .image.env）');
  // 发布 job 段不得依赖内网目标（release.toml 的内网目标只允许出现在 dry-run 校验段）
  const publishSection = wf.slice(wf.indexOf('  publish-crates:'));
  assert.ok(!publishSection.includes('release.toml'), '发布 job 不得依赖内网 release.toml 目标');
});


// ── release.toml 不带版本 ───────────────────────────────────────────────────
test('release.toml 不再持有 version 与 dialect（版本归 Cargo.toml，镜像统一多方言）', () => {
  const cfg = readReleaseConfig(REPO_ROOT);
  assert.equal(cfg.version, undefined);
  assert.equal(cfg.dialect, undefined);
  assert.ok(cfg.registry);
  assert.ok(cfg.repo);
});

test('rewritePathDeps 对自带 version 的 path 依赖不产生重复 version 键（1.8.1 发布实证 bug）', () => {
  const before = [
    'idevance_common_error = { path = "../common-error", version = "1.8.1" }',
    'idevance_common_telemetry = { path = "../common-telemetry", default-features = false, version = "1.8.1" }',
  ].join('\n');
  const after = rewritePathDeps(before, {
    crateVersions: { 'common-error': '1.8.1', 'common-telemetry': '1.8.1' },
    registry: 'kellnr',
    pkgNames: { 'common-error': 'idevance_common_error', 'common-telemetry': 'idevance_common_telemetry' },
  });
  for (const line of after.split('\n').filter((l) => l.includes('idevance_'))) {
    assert.equal(line.match(/version =/g)?.length, 1, '重复 version 键: ' + line);
    assert.ok(!line.includes('path ='), '残留 path: ' + line);
  }
  assert.ok(after.includes('idevance_common_error = { version = "1.8.1", registry = "kellnr" }'));
  assert.ok(after.includes('idevance_common_telemetry = { version = "1.8.1", registry = "kellnr", default-features = false }'));
});
