#!/usr/bin/env node
// 在主机上编译各 service 的 Rust 二进制（不进 Docker 编译容器）。
//
// 与 coder build images 的分工：
//   - build-docker.js 出的是发布镜像（Linux/musl，产物可直接进容器）。
//   - build-cargo.js 出的是主机本地产物，用于本机跑服务 / 快速验证能否编译通过。
//
// 用法：
//   node scripts/build-cargo.js                  # 全部 service，release
//   node scripts/build-cargo.js --debug          # 全部 service，debug
//   node scripts/build-cargo.js iam-service      # 指定 service（可多个）
//   node scripts/build-cargo.js --no-prune       # 跳过编译后旧产物清理
//
// target/ 剪枝：默认开启。编译时传 `--message-format=json-render-diagnostics`
// 收集本次触达的全部编译单元，全部编译通过后删除 target/ 中历史旧哈希、
// 旧增量缓存及其他 profile 目录，只保留最后一次编译的产物（下次仍可增量复用）。
const fs = require('node:fs');
const path = require('node:path');
const { chalk, section } = require('./lib/ui.js');
const { resolveRunner, fileUrl } = require('./lib/host-runner.js');
const { SERVICE_DIRS, SERVICE_PKG } = require('./lib/services.js');
const {
  createArtifactTracker,
  collectArtifactsFromJson,
  pruneTarget,
  formatBytes,
} = require('./lib/target-prune.js');

const ROOT = path.join(__dirname, '..');

// utoipa-swagger-ui build.rs 需要的 vendor zip（否则 build.rs 会去连 github.com）。
const SWAGGER_UI_ZIP = path.join(ROOT, 'infrastructure', 'vendor', 'swagger-ui-v5.17.14.zip');
const SWAGGER_UI_ENV_KEY = 'SWAGGER_UI_DOWNLOAD_URL';

function parseArgs(argv) {
  const opts = {
    profile: 'release',
    services: [],
    prune: true,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    switch (a) {
      case '--release': opts.profile = 'release'; break;
      case '--debug': opts.profile = 'debug'; break;
      case '--no-prune':
      case '--no-sweep':
        opts.prune = false;
        break;
      default:
        if (a.startsWith('-')) {
          console.warn(chalk.yellow(`[warn] 忽略未知参数: ${a}`));
        } else {
          opts.services.push(a);
        }
    }
  }
  return opts;
}

// 有 vendor zip 就注入 file:// URL，避免 build.rs 走网络。
function swaggerEnv() {
  if (process.env[SWAGGER_UI_ENV_KEY]) {
    return { [SWAGGER_UI_ENV_KEY]: process.env[SWAGGER_UI_ENV_KEY] };
  }
  if (!fs.existsSync(SWAGGER_UI_ZIP)) {
    console.warn(chalk.yellow(`[swagger-vendor] zip 不存在: ${SWAGGER_UI_ZIP}`));
    console.warn(chalk.yellow('[swagger-vendor] 先跑 `pnpm run assets:download`'));
    return {};
  }
  return { [SWAGGER_UI_ENV_KEY]: fileUrl(SWAGGER_UI_ZIP) };
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const runner = resolveRunner();

  const targets = opts.services.length > 0
    ? opts.services.filter((s) => SERVICE_DIRS[s])
    : Object.keys(SERVICE_DIRS);
  const unknown = opts.services.filter((s) => !SERVICE_DIRS[s]);
  for (const u of unknown) console.warn(chalk.yellow(`[warn] 未知 service: ${u}`));

  console.log(chalk.bold('\n=== cargo build (host) ==='));
  console.log(`  backend : ${runner.backend}`);
  console.log(`  repo    : ${runner.repoPath}`);
  console.log(`  profile : ${opts.profile}`);
  console.log(`  services: ${targets.join(', ')} (${targets.length})`);
  if (runner.missingMsvc) {
    console.warn(chalk.yellow(
      '[msvc] 未找到 Visual Studio Build Tools 的 vcvars64.bat；' +
      'ring / aws-lc-sys 的 C 依赖会在 build script 阶段失败。',
    ));
  }

  const env = swaggerEnv();
  const targetDir = path.resolve(ROOT, process.env.CARGO_TARGET_DIR || 'target');
  const tracker = createArtifactTracker();
  let jsonCaptureOk = true;

  const failed = [];
  for (const svc of targets) {
    section(`build ${svc}`);
    const args = ['build'];
    if (opts.profile === 'release') args.push('--release');
    args.push('-p', SERVICE_PKG[svc]);

    if (opts.prune) {
      args.push('--message-format=json-render-diagnostics');
      const res = runner.run('cargo', args, {
        env,
        stdio: ['inherit', 'pipe', 'inherit'],
        encoding: 'utf8',
        maxBuffer: 64 * 1024 * 1024,
      });
      if (res.error) jsonCaptureOk = false;
      if (res.status !== 0) {
        failed.push(svc);
      } else if (res.stdout) {
        collectArtifactsFromJson(res.stdout, targetDir, opts.profile, tracker);
      }
    } else {
      const res = runner.run('cargo', args, { env });
      if (res.status !== 0) failed.push(svc);
    }
  }

  // target/ 剪枝：仅在全部编译成功且 JSON 捕获完整时执行，只保留本次构建产物。
  if (opts.prune && targets.length > 0) {
    section('prune target');
    if (failed.length > 0) {
      console.warn(chalk.yellow('[prune] 编译存在失败，跳过清理以保留增量缓存'));
    } else if (!jsonCaptureOk) {
      console.warn(chalk.yellow('[prune] 未能完整读取 cargo JSON 输出，跳过清理'));
    } else {
      const report = pruneTarget(targetDir, opts.profile, tracker);
      if (report.skipped) {
        console.warn(chalk.yellow(`[prune] 跳过清理: ${report.reason}`));
      } else if (report.removedItems === 0) {
        console.log('target/ 无历史旧产物可清理');
      } else {
        const extra = report.otherProfilesRemoved.length > 0
          ? `（含旧 profile: ${report.otherProfilesRemoved.join(', ')}）`
          : '';
        console.log(
          `已清理 ${report.removedItems} 项旧产物，释放 ${chalk.green(formatBytes(report.freedBytes))}${extra}`,
        );
      }
    }
  }

  section('summary');
  console.log(`total : ${targets.length}`);
  console.log(`pass  : ${chalk.green(targets.length - failed.length)}`);
  console.log(`fail  : ${failed.length ? chalk.red(failed.length) : failed.length}`);
  for (const f of failed) console.log(`  ${chalk.red('-')} ${f}`);
  process.exit(failed.length ? 1 : 0);
}

main().catch((err) => {
  console.error(`build-cargo failed: ${err.message}`);
  if (err.stack) console.error(err.stack);
  process.exit(1);
});
