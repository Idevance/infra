#!/usr/bin/env node
'use strict';

// WP-0 phase 3: per-target test execution baseline.
// Runs every Cargo test target serially (one cargo process at a time), times it,
// and parses the libtest summary line. Does not modify any test.
//
// Usage:
//   node docs/testing/artifacts/measure-layers.js [--passes N] [--filter substr] [--target-file json]
//
// Environment (shared infra path, matches scripts/run-tests-docker conventions):
//   TEST_MYSQL_HOST=127.0.0.1 TEST_MYSQL_PORT=33306
//   TEST_PG_URL=postgres://postgres:coder@127.0.0.1:5434/coder
//   REDIS_URL=redis://:yourpassword@127.0.0.1:36379
//   CARGO_BUILD_JOBS=4   (host pagefile limit; do not raise)
//
// Output: docs/testing/artifacts/execution-baseline.json + .md

const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const root = path.resolve(__dirname, '..', '..', '..');
const outDir = __dirname;
const args = process.argv.slice(2);
function argValue(name, fallback) {
  const index = args.indexOf(name);
  return index >= 0 && args[index + 1] !== undefined ? args[index + 1] : fallback;
}
const passes = Number(argValue('--passes', '2'));
const filter = argValue('--filter', '');
const targetList = argValue('--targets', null); // exact target names, comma-separated
const features = argValue('--features', null);
const targetFile = argValue('--target-file', null);

function runTimed(command, args, env) {
  const start = process.hrtime.bigint();
  const result = spawnSync(command, args, {
    cwd: root, encoding: 'utf8', env,
    shell: process.platform === 'win32',
    maxBuffer: 256 * 1024 * 1024,
  });
  const elapsedMs = Math.round(Number(process.hrtime.bigint() - start) / 1e6);
  return { result, elapsedMs };
}

function parseSummary(output) {
  const summary = { passed: null, failed: null, ignored: null, measured: null, filtered_out: null, result_line: null, status: null };
  const match = output.match(/test result: (\w+)\.\s+(\d+) passed;\s+(\d+) failed;\s+(\d+) ignored;\s+(\d+) measured;\s+(\d+) filtered out/);
  if (match) {
    summary.status = match[1];
    summary.passed = Number(match[2]);
    summary.failed = Number(match[3]);
    summary.ignored = Number(match[4]);
    summary.measured = Number(match[5]);
    summary.filtered_out = Number(match[6]);
    summary.result_line = match[0];
  }
  const ran = output.match(/^(\d+) (?:running|tests)$/m);
  if (ran) summary.listed = Number(ran[1]);
  return summary;
}

function buildTargets(inventory) {
  const targets = [];
  for (const pkg of inventory.cargo.packages) {
    for (const target of pkg.test_targets) {
      let flavor;
      if (target.kind.includes('test')) flavor = 'test';
      else if (target.kind.includes('lib')) flavor = 'lib';
      else if (target.kind.includes('bin')) flavor = 'bin';
      else continue;
      targets.push({ pkg: pkg.name, target: target.name, flavor });
    }
  }
  return targets;
}

function main() {
  const inventory = JSON.parse(fs.readFileSync(targetFile || path.join(root, 'artifacts', 'test-inventory', 'inventory.json'), 'utf8'));
  let targets = buildTargets(inventory);
  if (filter) targets = targets.filter(item => (item.pkg + ' ' + item.target).includes(filter));
  if (targetList) {
    const wanted = new Set(targetList.split(',').map(name => name.trim()).filter(Boolean));
    targets = targets.filter(item => wanted.has(item.target));
  }

  const env = { ...process.env };
  if (!env.CARGO_BUILD_JOBS) env.CARGO_BUILD_JOBS = '4';

  const machine = {
    os: process.platform, arch: process.arch, node: process.version,
    env_used: {
      TEST_MYSQL_HOST: env.TEST_MYSQL_HOST || null,
      TEST_MYSQL_PORT: env.TEST_MYSQL_PORT || null,
      TEST_PG_URL: env.TEST_PG_URL ? env.TEST_PG_URL.replace(/:\/\/[^@]*@/, '://***@') : null,
      REDIS_URL: env.REDIS_URL ? env.REDIS_URL.replace(/:\/\/[^@]*@/, '://***@') : null,
      CARGO_BUILD_JOBS: env.CARGO_BUILD_JOBS,
      RUST_TEST_THREADS: env.RUST_TEST_THREADS || 'default',
      RUST_BACKTRACE: env.RUST_BACKTRACE || null,
    },
  };

  const results = [];
  for (let pass = 1; pass <= passes; pass++) {
    for (const item of targets) {
      // --lib 不接名字：`cargo test -p X --lib <name>` 会把 <name> 当测试名过滤器
      const cargoArgs = item.flavor === 'lib'
        ? ['test', '-p', item.pkg, '--lib']
        : ['test', '-p', item.pkg, '--' + item.flavor, item.target];
      if (features) cargoArgs.push('--features', features);
      const { result, elapsedMs } = runTimed('cargo', cargoArgs, env);
      const output = (result.stdout || '') + '\n' + (result.stderr || '');
      const summary = parseSummary(output);
      const record = {
        pass, pkg: item.pkg, target: item.target, flavor: item.flavor,
        cargo_args: cargoArgs.join(' '),
        elapsed_ms: elapsedMs,
        exit_code: result.status,
        ...summary,
      };
      results.push(record);
      const tag = summary.passed !== null
        ? summary.passed + 'p/' + summary.failed + 'f/' + summary.ignored + 'i'
        : 'no-summary';
      process.stdout.write(`[pass ${pass}] ${item.pkg} --${item.flavor} ${item.target}: ${elapsedMs}ms exit=${result.status} ${tag}\n`);
    }
    // compile-warm checkpoint: after pass 1 everything is compiled, so pass 2+ isolates execution time
  }

  const report = {
    schema_version: 1,
    generated_at: new Date().toISOString(),
    commit: inventory.commit,
    machine,
    passes,
    serial: true,
    results,
  };
  const suffixSrc = ((filter || '') + ' ' + (targetList || '')).trim().replace(/[^\w.-]+/g, '_');
  const suffix = suffixSrc ? '-' + suffixSrc.slice(0, 48) : '';
  fs.writeFileSync(path.join(outDir, 'execution-baseline' + suffix + '.json'), JSON.stringify(report, null, 2) + '\n');

  const lines = ['# WP-0 Execution Baseline (per target)', '', 'Generated: ' + report.generated_at, '', '| Pass | Package | Target | Flavor | ms | exit | passed | failed | ignored |', '|---:|---|---|---|---:|---:|---:|---:|---:|'];
  for (const item of results) {
    lines.push(`| ${item.pass} | ${item.pkg} | ${item.target} | ${item.flavor} | ${item.elapsed_ms} | ${item.exit_code} | ${item.passed ?? '-'} | ${item.failed ?? '-'} | ${item.ignored ?? '-'} |`);
  }
  fs.writeFileSync(path.join(outDir, 'execution-baseline' + suffix + '.md'), lines.join('\n') + '\n');
  process.stdout.write('\nWrote ' + path.join(outDir, 'execution-baseline.json') + '\n');
}

try {
  main();
} catch (error) {
  process.stderr.write(String(error.stack || error) + '\n');
  process.exitCode = 1;
}
