#!/usr/bin/env node
'use strict';

// WP-0: aggregate all execution-baseline-*.json into one summary table.
// Usage: node docs/testing/artifacts/aggregate-baselines.js
const fs = require('node:fs');
const path = require('node:path');
const dir = path.join(__dirname);
const inv = JSON.parse(fs.readFileSync(path.join(__dirname, '..', '..', '..', 'artifacts', 'test-inventory', 'inventory.json'), 'utf8'));

// target -> flavor + pkg
const meta = new Map();
inv.cargo.packages.forEach(p => p.test_targets.forEach(t => {
  const flavor = t.kind.includes('test') ? 'test' : t.kind.includes('lib') ? 'lib' : t.kind.includes('bin') ? 'bin' : 'other';
  meta.set(t.name, { pkg: p.name, flavor });
}));

const rows = [];
  for (const file of fs.readdirSync(dir).filter(f => f.startsWith('execution-baseline-') && f.endsWith('.json') && !f.includes('-ALL'))) {
  const j = JSON.parse(fs.readFileSync(path.join(dir, file), 'utf8'));
  for (const r of j.results) rows.push(r);
}
// keep the best pass1 record per (pkg,target,features) — later PG-arm runs carry --features
const seen = new Map();
for (const r of rows) {
  const key = r.pkg + '/' + r.target + '/' + (r.flavor || '?') + '/' + (r.cargo_args.includes('--features') ? 'pg' : 'default') + '/pass' + r.pass;
  if (!seen.has(key)) seen.set(key, r);
}

const out = [];
for (const r of [...seen.values()].sort((a, b) => a.pkg.localeCompare(b.pkg) || a.target.localeCompare(b.target))) {
  out.push({
    pkg: r.pkg, target: r.target, flavor: r.flavor || (meta.get(r.target) || {}).flavor,
    pass: r.pass, pg_arm: r.cargo_args.includes('--features'),
    elapsed_ms: r.elapsed_ms, exit_code: r.exit_code,
    passed: r.passed, failed: r.failed, ignored: r.ignored,
  });
}
const summary = {
  schema_version: 1, generated_at: new Date().toISOString(),
  total_records: out.length,
  pass1_wall_ms: out.filter(r => r.pass === 1).reduce((s, r) => s + r.elapsed_ms, 0),
  pass2_wall_ms: out.filter(r => r.pass === 2).reduce((s, r) => s + r.elapsed_ms, 0),
  rows: out,
};
fs.writeFileSync(path.join(dir, 'execution-baseline-ALL.json'), JSON.stringify(summary, null, 2) + '\n');
const csv = ['pkg,target,flavor,pass,pg_arm,elapsed_ms,exit,passed,failed,ignored'];
for (const r of out) csv.push([r.pkg, r.target, r.flavor, r.pass, r.pg_arm, r.elapsed_ms, r.exit_code, r.passed, r.failed, r.ignored].join(','));
fs.writeFileSync(path.join(dir, 'execution-baseline-ALL.csv'), csv.join('\n') + '\n');
process.stdout.write(`records=${out.length} pass1=${(summary.pass1_wall_ms / 1000).toFixed(1)}s pass2=${(summary.pass2_wall_ms / 1000).toFixed(1)}s\n`);
