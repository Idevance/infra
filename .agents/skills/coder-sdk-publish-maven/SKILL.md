---
name: coder-sdk-publish-maven
description: |
  Publish the Java SDK (sdk/java/) to the internal Reposilite Maven registry
  via the coder CLI (`coder release sdk java`), and to Maven Central via
  GitHub Actions. Use when the user says "publish java sdk", "publish maven",
  "release java sdk", "deploy maven artifacts", "发布 java sdk", "发布 maven",
  "Reposilite release", "maven deploy", or any equivalent intent.
---

# coder-sdk-publish-maven Skill

Java SDK（`sdk/java/`，多模块，groupId `io.github.luqizheng`）发布走两条互斥流水线：

| 流水线 | 目标 | 入口 | 版本格式 |
| --- | --- | --- | --- |
| **内网 Reposilite** | `http://10.1.1.12:18181/releases|snapshots` | `node packages/cli/bin/coder.js release sdk java [--dry-run]` | pom `<version>` 原样（release / `-SNAPSHOT` 皆可） |
| **公网 Maven Central** | Sonatype Central | `.github/workflows/java-sdk-maven-central.yml`（`vMAJOR.MINOR.PATCH` tag 触发） | 严格三段，不带 `-SNAPSHOT` |

## 内网发布（coder CLI）

### 命令与行为

```bash
# 预览（不执行 mvn）
node packages/cli/bin/coder.js release sdk java --dry-run

# 真实发布
node packages/cli/bin/coder.js release sdk java
```

实际执行的命令（`packages/cli/lib/sdk-publish.js::publishMaven`）：

```bash
mvn -f sdk/java/pom.xml -Preposilite-publishing deploy -DskipTests
```

关键语义：

- **仓库 URL 与快照路由的单一真相源**是 pom 的 `reposilite-publishing`
  profile（`<distributionManagement>`）。release / snapshot 由 pom
  `<version>` 是否带 `-SNAPSHOT` 后缀自动路由，CLI 不拼 URL。
  `--registry` 对 java 无效（显式 UsageError）。
- **版本真相源**是 pom 首个 `<version>`。bump = 手工编辑该行 +
  提交（无自动 rewrite、无 `versions:set`）。
- **profile 激活**：`-P` 显式激活会停用 activeByDefault 的 `java8`，
  但 pom 全局 properties 已钉 `maven.compiler.source/target=1.8`，
  字节码目标不受影响。

### 认证（唯一凭据来源）

`~/.m2/settings.xml` 需配置两个 `<server>`（id 与 pom distributionManagement 对齐）：

```xml
<server><id>reposilite-repository-releases</id><username>***</username><password>***</password></server>
<server><id>reposilite-repository-snapshots</id><username>***</username><password>***</password></server>
```

### 操作步骤

1. **改版本**：编辑 `sdk/java/pom.xml` 第 6 行 `<version>`（release 去
   `-SNAPSHOT`；快照加 `-SNAPSHOT`），`git commit`。
2. **测试**：`pnpm run sdk:test:java`（变体 `sdk:test:java:8|17|21`）。
   失败即停，不发布坏产物。
3. **dry-run**：`coder release sdk java --dry-run` —— 核对打印的版本。
4. **发布**：`coder release sdk java`。
5. **验证**：

```bash
curl -fsSL http://10.1.1.12:18181/releases/io/idevance/idevance-sdk-parent/1.8.6/idevance-sdk-parent-1.8.6.pom | head -20
```

### 预检脚本（可选）

`scripts/preflight.sh <release|snapshot> <version>` 仍可用（mvn/java 可用性、
pom XML 合法性、模块齐全、Reposilite 可达、settings.xml 凭据存在）。
注意：其中凭据 cascade 的 CLI 参数 / 环境变量 / wizard 配置层对应**已退役的
旧脚本**，对 CLI 流程只有 `~/.m2/settings.xml` 一层生效。

## 历史陷阱（87d1a86c 吸收 bug，已修复）

旧 `coder release publish maven` 被吸收进 `release sdk` 时，
`altDeploymentRepository` 第三段（URL 位）误传了 repositoryId 自己
（`reposilite-releases::default::reposilite-releases`），且丢失
snapshot 重定向——该命令自重构以来从未跑通过。2026-12-02 起改用
pom profile 方案（本文件现状），回归由 `packages/cli/test/release.test.js`
的 publishMaven 用例锁定（断言不含 `altDeploymentRepository`）。

## Maven Central — 公网发布（独立流程）

- 坐标 `io.github.luqizheng`；Java 源码包名仍是 `io.idevance.*`。
- 只由严格 `vMAJOR.MINOR.PATCH` tag 触发（`.github/workflows/java-sdk-maven-central.yml`）；
  PR / 分支 push 仅验证。
- 需要 secrets：`MVN_USERNAME`、`MVN_PASSWORD`、`GPG_PRIVATE_KEY`、
  `GPG_PASSPHRASE`。GPG 未配置前**不得打 release tag**。
- Central Publishing `autoPublish=false`：上传验证后需维护者到
  Sonatype Central 手动点 Publish。
- 绝不在验证时执行带 Central profile 的 `mvn deploy`；`reposilite-publishing`
  profile 在公网发布时必须保持未激活（避免私网 URL 进入公开 POM 元数据）。
- 详细指南：`docs-site/guides/java-sdk-publishing.md`。

## URL 权威源

唯一权威：`sdk/java/pom.xml` `<distributionManagement>`
（`http://10.1.1.12:18181/releases|snapshots`）。
`sdk/java/README.md` 已按 Maven Central 流程重写（坐标 `io.github.luqizheng`），
与 pom 无漂移。

## Rollback

- **snapshot**：发更高版本快照，消费者自动拉新（maven-metadata 最新优先）。
- **release**：Maven 约定不可变。发修复版本（如 `1.8.7`），**不要**删除已发版本。
- 没有 `mvn undeploy` 工作流，不要尝试删除坏 release。

## 排障速查

| 现象 | 原因 | 处理 |
| --- | --- | --- |
| `mvn deploy` 401 Unauthorized | `~/.m2/settings.xml` 缺对应 server id 或口令错 | 补 `reposilite-repository-releases` / `reposilite-repository-snapshots` 两个 `<server>` |
| `mvn: command not found` / spawn 失败 | Maven 未安装或不在 PATH（Windows 本机装于 `C:\tools\maven\apache-maven-3.9.16`，未入 PATH） | 将 `bin` 目录加入 PATH 后重跑 |
| CLI 失败只显示 `✗ mvn deploy failed` 无原因 | 仅旧版如此；现已回显 mvn 的 `[ERROR]` 行（含 401 详情） | 升级 CLI 后重跑即见完整原因 |
| deploy 报缺少 distributionManagement | 漏了 `-Preposilite-publishing`（绕过 CLI 直跑 mvn） | 用 CLI 入口，或手动加 profile |
| 发布了 `-SNAPSHOT` 却进了 releases | 不会发生（distributionManagement 自动路由）；若遇到，检查 pom 版本后缀 | 修正 pom 版本后重发 |
| `MAVEN_POM_MISSING` | `sdk/java/pom.xml` 不存在 | Java SDK 未初始化，先确认模块结构 |
| `--registry` 与 java 组合报 UsageError | 设计如此（java 无公网 override） | 去掉 `--registry` |

## 交叉引用

- **Rust crates**：`coder-sdk-publish-rust` 技能 / `coder release sdk rust`
- **npm TS 包**：`coder release sdk npm`（`@idevance/*`，发内部 npm Registry）
- **服务镜像**：`coder release images`（版本真相源根 `Cargo.toml`）
- **版本体检**：`coder release status --strict`
- **Central 指南**：`docs-site/guides/java-sdk-publishing.md`
- **模块清单权威源**：`sdk/java/pom.xml` `<modules>`
