#!/usr/bin/env node
'use strict';

// WP-0: enumerate Cargo test targets and test names without running test bodies.
// Non-Rust frameworks are reported as source-file counts only, never test counts.
const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const root = path.resolve(__dirname, '..');
const outputDir = path.join(root, 'artifacts', 'test-inventory');
const excluded = new Set(['.git', 'target', 'node_modules', 'dist', 'build', 'vendor', 'coverage', '.cache']);

function run(command, args, env) {
  const start = process.hrtime.bigint();
  const result = spawnSync(command, args, { cwd: root, encoding: 'utf8', env, shell: process.platform === 'win32', maxBuffer: 128 * 1024 * 1024 });
  const elapsedMs = Math.round(Number(process.hrtime.bigint() - start) / 1e6);
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(command + ' ' + args.join(' ') + ' failed (' + result.status + '):\n' + (result.stderr || ''));
  return { stdout: result.stdout || '', elapsedMs };
}

function walk(dir, visit) {
  if (!fs.existsSync(dir)) return;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.isDirectory() && excluded.has(entry.name)) continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(full, visit);
    else if (entry.isFile()) visit(full);
  }
}

function parseRustList(output) {
  const tests = [];
  const ignored = [];
  const benchmarks = [];
  for (const raw of output.split(/\\r?\\n/)) {
    const line = raw.trim();
    const item = line.match(/^(.+): (test|benchmark)$/);
    if (item) (item[2] === 'test' ? tests : benchmarks).push(item[1]);
    const ignoredItem = line.match(/^(.+): test \\(ignored\\)$/);
    if (ignoredItem) ignored.push(ignoredItem[1]);
  }
  return {
    test_case_count: tests.length,
    ignored_test_count: ignored.length,
    benchmark_count: benchmarks.length,
    test_names: tests,
    ignored_test_names: ignored,
    benchmark_names: benchmarks,
  };
}!/usr/bin/env node
'use strict';

// WP-0: enumerate Cargo test targets and test names without running test bodies.
// Non-Rust frameworks are reported as source-file counts only, never test counts.
const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const root = path.resolve(__dirname, '..');
const outputDir = path.join(root, 'artifacts', 'test-inventory');
const excluded = new Set(['.git', 'target', 'node_modules', 'dist', 'build', 'vendor', 'coverage', '.cache']);

function run(command, args, env) {
  const start = process.hrtime.bigint();
  const result = spawnSync(command, args, { cwd: root, encoding: 'utf8', env, shell: process.platform === 'win32', maxBuffer: 128 * 1024 * 1024 });
  const elapsedMs = Math.round(Number(process.hrtime.bigint() - start) / 1e6);
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(command + ' ' + args.join(' ') + ' failed (' + result.status + '):\n' + (result.stderr || ''));
  return { stdout: result.stdout || '', elapsedMs };
}

function walk(dir, visit) {
  if (!fs.existsSync(dir)) return;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.isDirectory() && excluded.has(entry.name)) continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(full, visit);
    else if (entry.isFile()) visit(full);
  }
}

function parseRustList(output) {
  const executables = [];
  let current = null;
  for (const raw of output.split(/\r?\n/)) {
    const line = raw.trim();
    const running = line.match(/^Running (?:unittests|tests|benches|doctests)\s+(.+?)\s+\((.+)\)$/i);
    if (running) {
      current = { target: running[1], executable: running[2], tests: [], ignored: [], benchmarks: [] };
      executables.push(current);
      continue;
    }
    const item = line.match(/^(.+): (test|benchmark)$/);
    if (item && current) (item[2] === 'test' ? current.tests : current.benchmarks).push(item[1]);
    const ignored = line.match(/^(.+): test \(ignored\)$/);
    if (ignored && current) current.ignored.push(ignored[1]);
  }
  return {
    executables,
    test_case_count: executables.reduce((n, x) => n + x.tests.length, 0),
    ignored_test_count: executables.reduce((n, x) => n + x.ignored.length, 0),
    benchmark_count: executables.reduce((n, x) => n + x.benchmarks.length, 0),
  };
}

function main() {
  fs.mkdirSync(outputDir, { recursive: true });
  const env = { ...process.env };
  const removed = [];
  for (const key of ['TEST_MYSQL_HOST', 'TEST_MYSQL_PORT', 'TEST_PG_URL', 'REDIS_URL', 'DATABASE_URL']) {
    if (Object.hasOwn(env, key)) { removed.push(key); delete env[key]; }
  }
  const swaggerZip = path.join(root, 'infrastructure', 'vendor', 'swagger-ui-v5.17.14.zip');
  if (!env.SWAGGER_UI_DOWNLOAD_URL && fs.existsSync(swaggerZip)) env.SWAGGER_UI_DOWNLOAD_URL = 'file:///' + swaggerZip.replace(/\\/g, '/');

  const metadata = JSON.parse(run('cargo', ['metadata', '--no-deps', '--format-version', '1'], env).stdout);
  const packages = metadata.packages.map(pkg => ({
    name: pkg.name,
    manifest_path: path.relative(root, pkg.manifest_path).replace(/\\/g, '/'),
    test_targets: pkg.targets.filter(t => t.test).map(t => ({
      name: t.name, kind: t.kind, src_path: path.relative(root, t.src_path).replace(/\\/g, '/'),
    })),
  }));
  const repetitions = [];
  let discovered;
  for (let i = 1; i <= 3; i++) {
    const listing = run('cargo', ['test', '--workspace', '--', '--list'], env);
    repetitions.push({ run: i, elapsed_ms: listing.elapsedMs, purpose: i === 1 ? 'initial build plus discovery' : 'warm-cache discovery' });
    if (i === 3) discovered = parseRustList(listing.stdout + '\\n' + listing.stderr);
  }

  const jsFiles = [], javaFiles = [], e2eFiles = [];
  walk(root, full => {
    const rel = path.relative(root, full).replace(/\\/g, '/');
    if (/\.(test|spec)\.(?:[cm]?[jt]sx?)$/i.test(rel)) jsFiles.push(rel);
    if (/\/src\/test\/java\/.*\.java$/i.test('/' + rel)) javaFiles.push(rel);
    if (rel.startsWith('tests/e2e/') && /\.[cm]?[jt]sx?$/i.test(rel)) e2eFiles.push(rel);
  });
  const result = {
    schema_version: 1,
    generated_at: new Date().toISOString(),
    commit: process.env.GITHUB_SHA || null,
    runner: { os: process.platform, arch: process.arch, node: process.version, rust: run('rustc', ['--version'], env).stdout.trim(), cargo: run('cargo', ['--version'], env).stdout.trim() },
    environment: { infrastructure_variables_removed: removed, test_bodies_executed: false, repetitions },
    cargo: { workspace_members: metadata.workspace_members.length, packages, test_target_count: packages.reduce((n, p) => n + p.test_targets.length, 0) },
    rust_test_discovery: discovered,
    non_rust: {
      javascript_typescript_test_source_files: jsFiles.sort(),
      java_test_source_files: javaFiles.sort(),
      e2e_source_files: e2eFiles.sort(),
      counts_are_source_files_not_test_cases: true,
    },
    limitations: [
      'Cargo --list compiles test targets but does not execute test bodies.',
      'Rust test counts cover executables emitted by this Cargo invocation.',
      'JavaScript/TypeScript and Java values are source-file counts, not test-case counts.',
      'No L1-L5 classification is inferred from file names.',
      'These timings measure build/discovery, not test execution performance.',
    ],
  };
  fs.writeFileSync(path.join(outputDir, 'inventory.json'), JSON.stringify(result, null, 2) + '\n');
  const lines = [
    '# WP-0 Test Inventory', '',
    '- Commit: ' + (result.commit || 'local'),
    '- Generated: ' + result.generated_at,
    '- Cargo workspace packages: ' + result.cargo.workspace_members,
    '- Cargo test targets: ' + result.cargo.test_target_count,
    '- Rust discovered test cases: ' + discovered.test_case_count,
    '- Rust ignored tests: ' + discovered.ignored_test_count,
    '- JS/TS test source files: ' + jsFiles.length + ' (file count only)',
    '- Java test source files: ' + javaFiles.length + ' (file count only)',
    '- E2E source files: ' + e2eFiles.length + ' (file count only)', '',
    '| Run | Elapsed (ms) | Purpose |', '|---:|---:|---|',
  ];
  for (const item of repetitions) lines.push('| ' + item.run + ' | ' + item.elapsed_ms + ' | ' + item.purpose + ' |');
  lines.push('', '> Discovery/build timing only; not a test-execution performance baseline.', '');
  fs.writeFileSync(path.join(outputDir, 'summary.md'), lines.join('\n'));
  process.stdout.write(lines.join('\n') + '\n');
}

try { main(); } catch (error) { process.stderr.write(String(error.stack || error) + '\n'); process.exitCode = 1; }
