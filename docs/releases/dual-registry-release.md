# 双 Registry 发布规范

**适用仓库：** `luqizheng/lmms`  
**发布策略：** 同一个经过验证的版本，分别发布到内网和公网 Registry。  
**唯一发布触发器：** 创建符合 `v*` 的 Git tag。

## 1. 触发规则（已裁决，2026-11-29）

**执行面划分：GitHub Actions 只发布公网目标；内网目标只在发布机用本地脚本发布。**

- `main` / `develop` branch push：不发布。
- Pull Request 创建、更新：只跑 release 计划 dry-run 校验，不发布。
- Pull Request 合并：不发布。
- 手动 workflow dispatch：不发布。
- 创建 `v*` tag：启动正式发布流水线 —— 校验通过后把公网制品发布出去（Rust crates → crates.io、TypeScript SDK → npmjs.org、服务镜像 → Docker Hub；Java SDK → Maven Central，由专用 workflow `java-sdk-maven-central.yml` 触发，上传后人工 Publish）。
- 非 `v*` tag：不触发任何 workflow；形如 `v1.x` 但不符合 semver 的 tag 会触发流水线并被 tag 校验硬拒。
- 内网目标（Kellnr / 内部 npm / zhcoder Docker Registry）：**永远不在 CI 发布**（GitHub 托管 runner 不可达内网），由发布机执行本地脚本（见 §4）。

发布流水线必须从 tag 对应的 commit checkout，并验证 tag 指向的 commit 已包含在 `main` 历史中。禁止移动或覆盖已存在的 tag。

## 2. 双目标发布矩阵

| 制品 | 内网目标（发布机本地脚本） | 公网目标（GitHub Actions，v* tag） |
|---|---|---|
| Rust crates / Rust SDK | Kellnr（`release.toml` 中配置） | crates.io 默认 registry（`--registry crates.io`，cargo 不带 `--registry` 参数） |
| TypeScript SDK | 内部 npm Registry（`release.toml` 中配置） | npmjs.org（`--registry https://registry.npmjs.org/`） |
| 服务镜像 | `zhcoder-docker-registry.com:8000/micro-server` | Docker Hub namespace（`--registry docker.io --repo <namespace> --no-pin`） |
| Java SDK | 内网 Reposilite（`reposilite-publishing` profile，发布机脚本） | Maven Central（`java-sdk-maven-central.yml`：签名上传 + 人工 Publish） |

两个目标必须分别执行 preflight、版本冲突检查和发布；任一目标失败不得伪报双目标发布成功。内部和公网版本状态必须分别记录。

## 3. 配置隔离要求

`release.toml` 是内网目标的配置真相源，不得为了公网发布而修改或覆盖它。公网目标必须通过显式参数传入 CLI，不能依赖环境中隐式的 Cargo/npm/Docker 默认目标。

- Rust：公网 crates.io 必须使用 Cargo 默认 registry 语义（不传私有 registry alias）；内部 Kellnr 使用显式 registry alias。
- npm：每次发布都显式指定 registry URL。
- Docker：每次发布都显式指定 registry 和 namespace。
- 内网发布成功后生成的 `.image.env` 必须保留内网镜像引用；公网镜像发布必须带 `--no-pin`（CLI 层保证不触碰内网 pin 文件），公网镜像引用由流水线日志留档。

CLI override（`coder release sdk`）：

- `release sdk rust --registry crates.io`：公网 crates.io（依赖改写不写 registry 字段，cargo publish 不带 `--registry` 参数）。
- `release sdk rust`（不传）：release.toml 的内网 Kellnr。
- `release sdk npm --registry <完整 URL>`：显式 registry；不传 = release.toml 内网 npm。
- `--registry` 不得与 `all` 组合（避免同一值被同时套到 rust 与 npm 两个生态）。

## 4. 实施状态（2026-11-29 裁决落地）

**已实施：** 公网发布入口已启用 —— `public-release.yml`：`v*` tag 触发 `validate` → `publish-crates` / `publish-npm` / `publish-docker`，凭据走 GitHub Secrets + `release-public` Environment；`java-sdk-maven-central.yml`：`v*` tag 触发 Java 校验 + 签名上传 Sonatype Central（`autoPublish=false`，人工 Publish）。两个 workflow 的 PR 阶段都只做校验、不发布。CLI 已支持显式公网目标 override（见 §3）。

**内网发布维持现状（发布机本地脚本，不走 CI）：**

```bash
# 发布机上（内网凭据已在发布机配置，release.toml 为内网目标真相源）
node packages/cli/bin/coder.js release images --push      # 内网镜像 + 更新 .image.env
node packages/cli/bin/coder.js release sdk rust           # 内网 Kellnr
node packages/cli/bin/coder.js release sdk npm            # 内部 npm Registry
node packages/cli/bin/coder.js release sdk java           # 内网 Reposilite（Maven）
```

**启用公网发布前必须人工核验（仓库外事项，无法在代码里保证）：**

1. GitHub Secrets 齐备且值有效：`CRATES`（crates.io token，映射到 `CARGO_REGISTRY_TOKEN`）、`NPMPUBLISHKEY`（npmjs publish token）、`DOCKER_USER_NAME` / `DOCKER_KEY`（Docker Hub 账号）、`MVN_USERNAME` / `MVN_PASSWORD`（Sonatype Central User Token）与 `GPG_PRIVATE_KEY` / `GPG_PASSPHRASE`（Java 签名）。token 需具备对应 registry 的 publish 权限。
2. `release-public` Environment 存在（首次发布时 GitHub 会自动创建；建议加 required reviewers 作为发布门禁）。
3. Docker Hub namespace（`DOCKER_USER_NAME`）下各服务仓库名可创建/可推送。
4. Sonatype Central namespace（`io.github.luqizheng`）可用；Central 插件 `autoPublish=false`——上传成功后**必须人工在 Central Portal 点 Publish**，workflow 成功 ≠ 已公开发布。
5. 公网版本与内网版本的对应关系人工记录（CI 不感知内网状态）。

## 5. 发布报告要求

每个 tag 必须生成一份报告，至少包含：

- tag、tag commit SHA、main 基线关系；
- Rust crate、npm package、Docker image 的名称与版本；
- 内网和公网每个目标的发布结果（PUBLISHED / ALREADY_EXISTS / FAILED / NOT_ATTEMPTED）；
- 每个 registry 的验证方式和可复核证据；
- 未发布制品、失败原因及后续动作；
- 明确区分“预检通过”和“制品已发布”。

不得将 workflow 成功、构建成功或 dry-run 成功描述为制品发布成功。
