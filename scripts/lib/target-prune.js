// target/ 精确剪枝：每次编译成功后只保留本次构建触达的产物，
// 删掉历史哈希产物、旧增量缓存与其他 profile 目录，无需依赖第三方工具。
//
// 原理：解析 `cargo build --message-format=json-render-diagnostics` 的
// 官方 JSON 输出流，100% 确定性地收集本次构建的活跃单元（不依赖文件系统
// atime），同时兼容：
//   - Cargo 1.98+/1.100+ 新布局：`target/<profile>/build/<pkg>/<hash>/`
//   - 旧版 Cargo 布局：`target/<profile>/.fingerprint/` + `deps/` + `build/`

const fs = require('node:fs');
const path = require('node:path');

const IS_WIN = process.platform === 'win32';
const HEX16_RE = /^[0-9a-f]{16}$/i;
const LEGACY_HASH_RE = /-([0-9a-f]{16})(?:\.|$)/i;
const TOP_DERIVED_EXTS = new Set(['.exe', '.pdb', '.rlib', '.dll', '.so', '.dylib', '.lib', '.exp']);

function normPath(p) {
  return String(p || '').replace(/\\/g, '/').replace(/\/+$/, '');
}

function normKey(s) {
  return IS_WIN ? s.toLowerCase() : s;
}

function createArtifactTracker() {
  return {
    artifactCount: 0,
    buildUnits: new Set(),        // normKey("pkg/hash")
    topFiles: new Set(),          // normKey(filename) at target/<profile>/
    topFilePaths: new Set(),      // original abs paths at target/<profile>/
    topBinTargets: [],            // fallback if hardlinks unavailable
    depsFiles: new Set(),         // normKey(filename) at target/<profile>/deps/
    legacyHashes: new Set(),      // lowercase 16-hex hashes (Cargo < 1.98)
    crateTargetCounts: new Map(), // crate_name -> Set<targetKey>
  };
}

function extractPkgName(packageId, fallback) {
  if (!packageId) return fallback || '';
  const hashIdx = packageId.lastIndexOf('#');
  if (hashIdx === -1) return fallback || '';
  const tail = packageId.slice(hashIdx + 1);
  const atIdx = tail.indexOf('@');
  const raw = atIdx === -1 ? tail : tail.slice(0, atIdx);
  return raw || fallback || '';
}

function addTopFileAndCompanions(acc, filename) {
  acc.topFiles.add(normKey(filename));
  const ext = path.extname(filename);
  if (TOP_DERIVED_EXTS.has(ext.toLowerCase())) {
    const stem = filename.slice(0, -ext.length);
    acc.topFiles.add(normKey(`${stem}.d`));
  }
}

/**
 * 解析单次 `cargo build --message-format=json-render-diagnostics` 的 stdout，
 * 累加写入 tracker。
 */
function collectArtifactsFromJson(stdout, targetDir, profile, acc) {
  const profileDir = path.join(targetDir, profile);
  const profilePrefix = `${normKey(normPath(profileDir))}/`;
  const lines = String(stdout || '').split(/\r?\n/);

  for (const line of lines) {
    if (!line || line[0] !== '{') continue;
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      continue;
    }

    if (msg.reason !== 'compiler-artifact' && msg.reason !== 'build-script-executed') {
      continue;
    }
    acc.artifactCount += 1;

    const paths = [];
    if (Array.isArray(msg.filenames)) paths.push(...msg.filenames);
    if (msg.executable) paths.push(msg.executable);
    if (msg.out_dir) paths.push(msg.out_dir);

    let hasTopLevel = false;
    for (const rawPath of paths) {
      if (!rawPath) continue;
      const np = normPath(rawPath);
      const nk = normKey(np);
      if (!nk.startsWith(profilePrefix)) continue;

      const rel = np.slice(profilePrefix.length);
      const parts = rel.split('/');

      if (parts.length === 1) {
        hasTopLevel = true;
        addTopFileAndCompanions(acc, parts[0]);
        acc.topFilePaths.add(rawPath);
      } else if (parts[0].toLowerCase() === 'build' && parts.length >= 3 && HEX16_RE.test(parts[2])) {
        acc.buildUnits.add(normKey(`${parts[1]}/${parts[2]}`));
      } else if (parts[0].toLowerCase() === 'build' && parts.length >= 2) {
        const m = parts[1].match(LEGACY_HASH_RE);
        if (m) acc.legacyHashes.add(m[1].toLowerCase());
      } else if (parts[0].toLowerCase() === 'deps' && parts.length >= 2) {
        acc.depsFiles.add(normKey(parts[1]));
        const m = parts[1].match(LEGACY_HASH_RE);
        if (m) acc.legacyHashes.add(m[1].toLowerCase());
      }
    }

    if (msg.reason === 'compiler-artifact' && msg.target && msg.target.name) {
      const crateName = String(msg.target.name).replace(/-/g, '_');
      const kinds = Array.isArray(msg.target.kind) ? msg.target.kind : [];
      const targetKey = `${kinds.join(',')}:${crateName}`;
      if (!acc.crateTargetCounts.has(crateName)) {
        acc.crateTargetCounts.set(crateName, new Set());
      }
      acc.crateTargetCounts.get(crateName).add(targetKey);

      if (hasTopLevel || msg.executable) {
        acc.topBinTargets.push({
          pkgName: extractPkgName(msg.package_id, crateName),
          targetName: crateName,
          kinds,
        });
      }
    }
  }
}

/** 递归统计路径占用字节数（删除前统计）。 */
function measureSize(targetPath) {
  let st;
  try {
    st = fs.lstatSync(targetPath);
  } catch {
    return 0;
  }
  if (!st.isDirectory()) return st.size;
  let total = 0;
  let entries;
  try {
    entries = fs.readdirSync(targetPath, { withFileTypes: true });
  } catch {
    return 0;
  }
  for (const e of entries) {
    total += measureSize(path.join(targetPath, e.name));
  }
  return total;
}

/** 计算目录内最新 mtime（毫秒），用于 incremental 保留最新项。 */
function latestMtimeMs(dirPath) {
  let latest = 0;
  let entries;
  try {
    latest = fs.statSync(dirPath).mtimeMs;
    entries = fs.readdirSync(dirPath, { withFileTypes: true });
  } catch {
    return latest;
  }
  for (const e of entries) {
    try {
      const st = fs.statSync(path.join(dirPath, e.name));
      if (st.mtimeMs > latest) latest = st.mtimeMs;
    } catch {
      // ignore disappearing files
    }
  }
  return latest;
}

function removeEntry(fullPath, stats) {
  const bytes = measureSize(fullPath);
  try {
    fs.rmSync(fullPath, { recursive: true, force: true });
    stats.removedItems += 1;
    stats.freedBytes += bytes;
    return true;
  } catch {
    return false;
  }
}

/**
 * 顶层产物（如 target/debug/token_service.exe）在 Cargo 1.100 新布局下是
 * `target/debug/build/<pkg>/<hash>/out/<file>` 的硬链接。通过 (dev, ino)
 * 精确反查对应的 `<pkg>/<hash>`，避免遗漏任何 bin 单元。
 */
function resolveHardlinkedBuildUnits(profileDir, acc) {
  const buildDir = path.join(profileDir, 'build');
  if (!fs.existsSync(buildDir)) return;

  // 1. 收集顶层文件的 (basename -> Set<dev:ino>)
  const byName = new Map();
  for (const p of acc.topFilePaths) {
    try {
      const st = fs.statSync(p, { bigint: true });
      const base = normKey(path.basename(p));
      if (!byName.has(base)) byName.set(base, new Set());
      byName.get(base).add(`${st.dev}:${st.ino}`);
    } catch {
      // ignore
    }
  }

  // 2. 扫描尚未登记的 build/<pkg>/<hash>/out/ 匹配硬链接
  if (byName.size > 0) {
    let pkgs;
    try {
      pkgs = fs.readdirSync(buildDir, { withFileTypes: true });
    } catch {
      pkgs = [];
    }
    for (const pkg of pkgs) {
      if (!pkg.isDirectory()) continue;
      const pkgDir = path.join(buildDir, pkg.name);
      let hashes;
      try {
        hashes = fs.readdirSync(pkgDir, { withFileTypes: true });
      } catch {
        continue;
      }
      for (const h of hashes) {
        if (!h.isDirectory() || !HEX16_RE.test(h.name)) continue;
        const unitKey = normKey(`${pkg.name}/${h.name}`);
        if (acc.buildUnits.has(unitKey)) continue;
        const outDir = path.join(pkgDir, h.name, 'out');
        let files;
        try {
          files = fs.readdirSync(outDir, { withFileTypes: true });
        } catch {
          continue;
        }
        for (const f of files) {
          if (!f.isFile()) continue;
          const inodes = byName.get(normKey(f.name));
          if (!inodes) continue;
          try {
            const st = fs.statSync(path.join(outDir, f.name), { bigint: true });
            if (inodes.has(`${st.dev}:${st.ino}`)) {
              acc.buildUnits.add(unitKey);
              break;
            }
          } catch {
            // ignore
          }
        }
      }
    }
  }

  // 3. 非硬链接卷兜底：按 fingerprint/bin-<name> 取最新 mtime
  for (const t of acc.topBinTargets) {
    const pkgDir = path.join(buildDir, t.pkgName);
    if (!fs.existsSync(pkgDir)) continue;
    const fpNames = [];
    if (t.kinds.includes('bin')) fpNames.push(`bin-${t.targetName}`);
    if (t.kinds.includes('lib') || t.kinds.includes('rlib')) fpNames.push(`lib-${t.targetName}`);
    if (fpNames.length === 0) continue;

    let hashes;
    try {
      hashes = fs.readdirSync(pkgDir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const fpName of fpNames) {
      let alreadyKept = false;
      let newest = null;
      for (const h of hashes) {
        if (!h.isDirectory() || !HEX16_RE.test(h.name)) continue;
        const fpFile = path.join(pkgDir, h.name, 'fingerprint', fpName);
        if (!fs.existsSync(fpFile)) continue;
        const unitKey = normKey(`${t.pkgName}/${h.name}`);
        if (acc.buildUnits.has(unitKey)) {
          alreadyKept = true;
          break;
        }
        try {
          const mtime = fs.statSync(fpFile).mtimeMs;
          if (!newest || mtime > newest.mtime) newest = { unitKey, mtime };
        } catch {
          // ignore
        }
      }
      if (!alreadyKept && newest) {
        acc.buildUnits.add(newest.unitKey);
      }
    }
  }
}

function isCargoProfileDir(dirPath, name) {
  if (name === 'debug' || name === 'release') return true;
  return fs.existsSync(path.join(dirPath, '.cargo-lock'))
    || fs.existsSync(path.join(dirPath, '.cargo-build-lock'))
    || fs.existsSync(path.join(dirPath, '.fingerprint'));
}

function detectNewLayout(buildDir) {
  if (!fs.existsSync(buildDir)) return false;
  let pkgs;
  try {
    pkgs = fs.readdirSync(buildDir, { withFileTypes: true });
  } catch {
    return false;
  }
  for (const pkg of pkgs) {
    if (!pkg.isDirectory()) continue;
    let children;
    try {
      children = fs.readdirSync(path.join(buildDir, pkg.name), { withFileTypes: true });
    } catch {
      continue;
    }
    for (const c of children) {
      if (c.isDirectory() && HEX16_RE.test(c.name)
        && fs.existsSync(path.join(buildDir, pkg.name, c.name, 'fingerprint'))) {
        return true;
      }
    }
  }
  return false;
}

function pruneIncremental(incDir, crateTargetCounts, stats) {
  if (!fs.existsSync(incDir) || crateTargetCounts.size === 0) return;
  let entries;
  try {
    entries = fs.readdirSync(incDir, { withFileTypes: true });
  } catch {
    return;
  }

  const byCrate = new Map();
  for (const e of entries) {
    if (!e.isDirectory()) continue;
    const dashIdx = e.name.lastIndexOf('-');
    if (dashIdx <= 0) continue;
    const crateName = e.name.slice(0, dashIdx);
    const full = path.join(incDir, e.name);
    if (!crateTargetCounts.has(crateName)) {
      removeEntry(full, stats);
      continue;
    }
    if (!byCrate.has(crateName)) byCrate.set(crateName, []);
    byCrate.get(crateName).push({ full, mtime: latestMtimeMs(full) });
  }

  for (const [crateName, dirs] of byCrate.entries()) {
    const keepN = Math.max(1, crateTargetCounts.get(crateName).size);
    dirs.sort((a, b) => b.mtime - a.mtime);
    for (let i = keepN; i < dirs.length; i += 1) {
      removeEntry(dirs[i].full, stats);
    }
    // 保留下来的目录里，如果积累了多个 session（s-*），只留最新的 1 个
    for (let i = 0; i < Math.min(keepN, dirs.length); i += 1) {
      pruneIncrementalSessions(dirs[i].full, stats);
    }
  }
}

function pruneIncrementalSessions(crateIncDir, stats) {
  let entries;
  try {
    entries = fs.readdirSync(crateIncDir, { withFileTypes: true });
  } catch {
    return;
  }
  const sessions = [];
  for (const e of entries) {
    if (e.isDirectory() && e.name.startsWith('s-')) {
      const full = path.join(crateIncDir, e.name);
      sessions.push({ name: e.name, full, mtime: latestMtimeMs(full) });
    }
  }
  if (sessions.length <= 1) return;
  sessions.sort((a, b) => b.mtime - a.mtime);
  const keepPrefix = sessions[0].name.split('-').slice(0, 3).join('-');
  for (let i = 1; i < sessions.length; i += 1) {
    removeEntry(sessions[i].full, stats);
  }
  for (const e of entries) {
    if (e.isFile() && e.name.startsWith('s-') && e.name.endsWith('.lock')) {
      const lockPrefix = e.name.slice(0, -'.lock'.length);
      if (lockPrefix !== keepPrefix) {
        removeEntry(path.join(crateIncDir, e.name), stats);
      }
    }
  }
}

function pruneLegacyDir(dirPath, keepHashes, stats) {
  if (!fs.existsSync(dirPath)) return;
  let entries;
  try {
    entries = fs.readdirSync(dirPath, { withFileTypes: true });
  } catch {
    return;
  }
  for (const e of entries) {
    const m = e.name.match(LEGACY_HASH_RE);
    if (!m) continue;
    if (!keepHashes.has(m[1].toLowerCase())) {
      removeEntry(path.join(dirPath, e.name), stats);
    }
  }
}

/**
 * 剪枝 target/ 目录，只保留本次构建触达的产物。
 *
 * @returns {{ skipped: boolean, reason?: string, removedItems: number, freedBytes: number, otherProfilesRemoved: string[] }}
 */
function pruneTarget(targetDir, activeProfile, acc) {
  const stats = {
    skipped: false,
    removedItems: 0,
    freedBytes: 0,
    otherProfilesRemoved: [],
  };

  if (!fs.existsSync(targetDir)) {
    return { ...stats, skipped: true, reason: 'target directory does not exist' };
  }
  if (!acc || acc.artifactCount === 0) {
    return { ...stats, skipped: true, reason: 'no cargo artifacts recorded (fail-safe skip)' };
  }

  // 1. 删除非当前 profile 的其他构建 profile 目录（如 debug <-> release 切换）
  for (const entry of fs.readdirSync(targetDir, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    if (normKey(entry.name) === normKey(activeProfile)) continue;
    const full = path.join(targetDir, entry.name);
    if (isCargoProfileDir(full, entry.name)) {
      if (removeEntry(full, stats)) {
        stats.otherProfilesRemoved.push(entry.name);
      }
    }
  }

  const profileDir = path.join(targetDir, activeProfile);
  if (!fs.existsSync(profileDir)) return stats;

  const buildDir = path.join(profileDir, 'build');
  const hasNewLayout = detectNewLayout(buildDir);
  const hasLegacyLayout = fs.existsSync(path.join(profileDir, '.fingerprint'));

  // 2. 新布局：精确清理 target/<profile>/build/<pkg>/<hash>
  if (hasNewLayout) {
    resolveHardlinkedBuildUnits(profileDir, acc);
    if (acc.buildUnits.size > 0) {
      for (const pkg of fs.readdirSync(buildDir, { withFileTypes: true })) {
        if (!pkg.isDirectory()) continue;
        const pkgDir = path.join(buildDir, pkg.name);
        let remaining = 0;
        for (const h of fs.readdirSync(pkgDir, { withFileTypes: true })) {
          const full = path.join(pkgDir, h.name);
          if (h.isDirectory() && HEX16_RE.test(h.name)) {
            if (acc.buildUnits.has(normKey(`${pkg.name}/${h.name}`))) {
              remaining += 1;
            } else {
              removeEntry(full, stats);
            }
          } else {
            remaining += 1;
          }
        }
        if (remaining === 0) {
          removeEntry(pkgDir, stats);
        }
      }
    }
  }

  // 3. 旧布局向后兼容（Cargo < 1.98）
  if (hasLegacyLayout && acc.legacyHashes.size > 0) {
    pruneLegacyDir(path.join(profileDir, '.fingerprint'), acc.legacyHashes, stats);
    pruneLegacyDir(path.join(profileDir, 'deps'), acc.legacyHashes, stats);
    if (!hasNewLayout) {
      pruneLegacyDir(buildDir, acc.legacyHashes, stats);
    }
  }

  // 4. 新布局下清理 deps/ 里残余的非活跃文件
  if (hasNewLayout && !hasLegacyLayout) {
    const depsDir = path.join(profileDir, 'deps');
    if (fs.existsSync(depsDir)) {
      for (const e of fs.readdirSync(depsDir, { withFileTypes: true })) {
        if (!acc.depsFiles.has(normKey(e.name))) {
          removeEntry(path.join(depsDir, e.name), stats);
        }
      }
    }
  }

  // 5. 清理当前 profile 顶层旧产物文件（豁免 .cargo-* 锁文件）
  if (acc.topFiles.size > 0) {
    for (const e of fs.readdirSync(profileDir, { withFileTypes: true })) {
      if (!e.isFile()) continue;
      if (e.name.startsWith('.cargo-')) continue;
      if (!acc.topFiles.has(normKey(e.name))) {
        removeEntry(path.join(profileDir, e.name), stats);
      }
    }
  }

  // 6. 清理 incremental/ 中旧 crate / 旧 hash / 旧 session
  pruneIncremental(path.join(profileDir, 'incremental'), acc.crateTargetCounts, stats);

  return stats;
}

function formatBytes(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KB', 'MB', 'GB', 'TB'];
  let v = bytes / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i += 1;
  }
  return `${v.toFixed(1)} ${units[i]}`;
}

module.exports = {
  createArtifactTracker,
  collectArtifactsFromJson,
  pruneTarget,
  formatBytes,
};
