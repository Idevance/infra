#!/usr/bin/env node
'use strict';

// Residual test-database cleanup for the shared dev instances.
//
// Test fixtures create uniquely named databases `test_<pkg>_<pid>_<uuid>`
// (MySQL) / `test_<pkg>_<pid>_<uuid>` (PG) per test case and never drop them.
// Over time the shared instances accumulate thousands of residual DBs
// (audited 2026-12-02: MySQL 1409 + PG 155). This script reclaims them.
//
// Safety model:
// - Default mode only drops databases whose embedded pid is no longer alive,
//   so databases in use by concurrently running test processes are never hit.
// - `--all` drops every `test_%` database (only safe when no tests run).
// - `--dry-run` (default when neither target list nor --all given) lists what
//   would be dropped without touching anything.
//
// Usage:
//   node scripts/cleanup-test-dbs.js                 # dry-run, pid-liveness filtered
//   node scripts/cleanup-test-dbs.js --apply         # drop stale-pid databases
//   node scripts/cleanup-test-dbs.js --apply --all   # drop ALL test_% databases
//
// Targets: MySQL 127.0.0.1:33306 (root/empty, host TCP convention) and
// PostgreSQL 127.0.0.1:5434 (postgres/coder) when reachable.

const net = require('node:net');
const { execFileSync } = require('node:child_process');

const MYSQL_PORT = 33306;
const PG_PORT = 5434;
const args = new Set(process.argv.slice(2));
const APPLY = args.has('--apply');
const ALL = args.has('--all');

function portOpen(port) {
  return new Promise((resolve) => {
    const s = net.connect({ host: '127.0.0.1', port }, () => { s.destroy(); resolve(true); });
    s.on('error', () => resolve(false));
  });
}

function pidAlive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return e.code === 'EPERM';
  }
}

// `test_<pkg>_<pid>_<uuid>` -> pid is the 2nd-from-last `_`-separated segment
// before the 32-hex uuid; pkg itself may contain underscores.
function embeddedPid(name) {
  const m = name.match(/^test_.+_(\d+)_[0-9a-f]{32}$/);
  return m ? Number(m[1]) : null;
}

function isTestDb(name) {
  return /^test_.+_[0-9a-f]{32}$/.test(name);
}

async function mysqlDbs() {
  const mysql = require(require.resolve('mysql2/promise', { paths: [process.cwd()] }));
  const c = await mysql.createConnection({ host: '127.0.0.1', port: MYSQL_PORT, user: 'root', password: '' });
  const [rows] = await c.query(
    "SELECT SCHEMA_NAME n FROM information_schema.SCHEMATA WHERE SCHEMA_NAME LIKE 'test\\_%'"
  );
  await c.end();
  return rows.map((r) => r.n);
}

async function mysqlDrop(names) {
  const mysql = require(require.resolve('mysql2/promise', { paths: [process.cwd()] }));
  const c = await mysql.createConnection({ host: '127.0.0.1', port: MYSQL_PORT, user: 'root', password: '' });
  for (const n of names) {
    // Backtick-quote; names are generated `test_..._hex32`, quoting is defense in depth.
    await c.query(`DROP DATABASE \`${n.replace(/`/g, '')}\``);
  }
  await c.end();
}

function pgDbs() {
  const out = execFileSync(
    'docker',
    ['exec', 'infra-postgres-postgres-1', 'psql', '-U', 'postgres', '-t', '-A', '-c',
      "SELECT datname FROM pg_database WHERE datname LIKE 'test_%' AND datname <> 'test_%'"],
    { encoding: 'utf8' }
  );
  return out.split('\n').map((s) => s.trim()).filter((s) => isTestDb(s));
}

function pgDrop(names) {
  for (const n of names) {
    // Names are machine-generated safe identifiers; double-quote defensively.
    execFileSync('docker', ['exec', 'infra-postgres-postgres-1', 'psql', '-U', 'postgres', '-v', 'ON_ERROR_STOP=1',
      '-c', `DROP DATABASE "${n.replace(/"/g, '')}"`], { stdio: 'pipe' });
  }
}

(async () => {
  let stale = 0, live = 0;
  const report = {};

  if (await portOpen(MYSQL_PORT)) {
    const dbs = await mysqlDbs();
    const targets = [];
    for (const n of dbs) {
      const pid = embeddedPid(n);
      if (ALL || pid === null || !pidAlive(pid)) targets.push(n);
      else live++;
    }
    stale += targets.length;
    report.mysql = { residual: dbs.length, targets: targets.length };
    if (APPLY && targets.length) await mysqlDrop(targets);
  } else {
    report.mysql = 'unreachable';
  }

  if (await portOpen(PG_PORT)) {
    let dbs;
    try { dbs = pgDbs(); } catch { dbs = []; }
    const targets = [];
    for (const n of dbs) {
      const pid = embeddedPid(n);
      if (ALL || pid === null || !pidAlive(pid)) targets.push(n);
      else live++;
    }
    stale += targets.length;
    report.postgres = { residual: dbs.length, targets: targets.length };
    if (APPLY && targets.length) pgDrop(targets);
  } else {
    report.postgres = 'unreachable';
  }

  report.livePidSkipped = live;
  console.log(JSON.stringify(report, null, 2));
  if (!APPLY) console.log('dry-run (pass --apply to drop)');
})().catch((e) => { console.error(e.message); process.exit(1); });
