# SDK Java 发布修复与 coder-sdk-publish-maven 技能重写 — 设计

> 日期：2026-12-02 ｜ 分支：`docs/sdk-publish-maven-skill-rewrite`
> 来源：docs-hygiene 清理工单遗留项——`coder-sdk-publish-maven` 技能整体基于已删除的旧发布流。

## 1. 背景与核实结论

Java SDK 发布在 87d1a86c（`release sdk` 重构）时把旧 `maven-publish.js` 吸收进
`packages/cli/lib/sdk-publish.js::publishMaven`，但吸收不完整，产生功能 bug：

| # | 问题 | 证据 |
|---|---|---|
| 1 | `-DaltDeploymentRepository` 第三段（URL 位）传的是 repositoryId 自己（`reposilite-releases::default::reposilite-releases`），Maven 会向字面量 id 部署，必然失败 | `sdk-publish.js:385`；旧脚本 `maven-publish.js:283` 拼 `${repoId}::default::${真实URL}` |
| 2 | `-DaltSnapshotDeploymentRepository` 丢失，snapshot 路由不可控 | 旧脚本 L284 |
| 3 | CLI 测试零覆盖 java 路径 | `release.test.js` 无 publishMaven 断言 |
| 4 | `release.toml [sdk] maven_repository_id` 只够做认证 id，不足以定位仓库 URL；`.mvn/settings.xml` 不存在（release.toml 注释指向它，已过期） | `release.toml`；`ls .mvn` 失败 |
| 5 | 旧技能正文引用的 `pnpm run sdk:publish:release|snapshot` 脚本、`release publish maven` 子命令、`coder-service-release` 技能、`packages:publish` 均已不存在 | grep + `coder.js --help` |

现状锚点（保持不变的既成事实）：

- 版本真相源：`sdk/java/pom.xml` 首个 `<version>`（当前 1.1.4），无 `versions:set` 自动 bump。
- pom 已有 `reposilite-publishing` profile（`distributionManagement` 指向
  `http://192.168.2.12:18181/releases|snapshots`，server id
  `reposilite-repository-releases` / `reposilite-repository-snapshots`）。
- Maven Central 公网发布走 GitHub Actions（`java-sdk-maven-central.yml` +
  `central-publishing` / `central-release` profile），与内网流程互斥。
- 全局 properties 已钉 `maven.compiler.source/target=1.8`，`java8` 是
  activeByDefault profile（`-P` 显式激活会使其失效，但全局 properties 兜底，无行为差异）。

## 2. 用户裁决

**方案 A：用 pom profile**。CLI 不再自己拼 URL/凭据语义，
`distributionManagement` 是仓库 URL 与快照路由的单一真相源。

## 3. 改动清单

### 3.1 `packages/cli/lib/sdk-publish.js`（publishMaven）

- 移除 `repositoryId` 参数与 `altDeploymentRepository` 拼接。
- 命令改为：`mvn -f sdk/java/pom.xml -Preposilite-publishing deploy -DskipTests`。
- dry-run 仍只打计划（版本从 pom 读取），不执行 mvn。
- 保留 `MAVEN_POM_MISSING` guard。
- 认证：`~/.m2/settings.xml` 需含上述两个 server id（写入技能文档；
  release.toml 注释同步指向）。

### 3.2 `packages/cli/commands/release.js`

- `release sdk` java 分支不再传 `repositoryId`。
- `--registry` 与 `java` 组合 → UsageError（与 `all` 组合守卫同风格）。
- examples 增补 `coder release sdk java --dry-run`。

### 3.3 `packages/cli/lib/release-toml.js` + `release.toml`

- 删除 `maven_repository_id`（DEFAULT_SDK 与解析两处）及 release.toml 对应行；
  注释改指 pom profile + `~/.m2/settings.xml`。

### 3.4 `packages/cli/test/release.test.js`

新增 3 个用例：

1. publishMaven 真实模式：fake exec 断言含 `-Preposilite-publishing` / `deploy` /
   `-DskipTests`，且**不含** `altDeploymentRepository`（回归锁定 bug 1）。
2. dry-run：不执行 mvn，仅打印计划。
3. pom 缺失 → `MAVEN_POM_MISSING`。

### 3.5 `.agents/skills/coder-sdk-publish-maven/SKILL.md` 整体重写

- 入口统一为 `node packages/cli/bin/coder.js release sdk java [--dry-run]`。
- release/snapshot 由 pom 版本后缀 + `distributionManagement` 自动路由。
- 版本 bump = 手工编辑 pom + 提交（无自动 rewrite）。
- 认证：`~/.m2/settings.xml` 两个 server id（唯一凭据来源）。
- 保留：Central 公网流程说明、rollback 不可变约定、preflight.sh
  （仍可用，但注明其中凭据 cascade 的 CLI/env/wizard 层对应旧脚本，已随
  脚本退役；对 CLI 流程以 `~/.m2/settings.xml` 为准）。
- 修正失效交叉引用：`coder-service-release`（不存在）→ `coder release images`；
  `packages:publish`（不存在）→ `coder release sdk npm`；CI java publish job
  已删（发布走发布机 CLI）；URL 权威源唯一化为 pom distributionManagement。

## 4. 验证

- `pnpm --filter @digua/cli test` 全绿。
- `coder release sdk java --dry-run` 输出计划（version 1.1.4）。
- `coder release sdk java --registry x` → UsageError。
- 真实部署不在本工单执行（需发布机网络与 settings.xml 凭据）。

## 5. 不做

- 不动 `preflight.sh` 本体（保守保留；其中 wizard/env 凭据层随旧脚本退役，
  文档标注即可）。
- 不动 Maven Central 的 GitHub Actions 流程。
- `sdk/java/README.md` 的 `mvn.kudi.repos` 域名漂移属另一遗留项（TODO），
  本工单只把权威源写进技能文档，不改 README。
