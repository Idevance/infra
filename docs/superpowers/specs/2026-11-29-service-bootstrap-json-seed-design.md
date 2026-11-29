# 服务身份 seed 改为 JSON 文件（SERVICE_BOOTSTRAP_FILE）

> 日期：2026-11-29
> 关联：`services/token-service`（启动 seed）、`infrastructure/lmms-dev`（compose/env）
> 范围：token-service 启动初始化 + dev 部署配置；不改表结构、不改交换协议、
> 不改管理面 rotate/禁用 API
> 风险：低（seed 数据来源切换；按 owner 幂等语义不变；dev 默认值行为不变）

---

## 1. 背景与裁决

现状：服务身份（bootstrap token）通过两个**按位置对齐的 CSV env**
（`SERVICE_BOOTSTRAP_OWNERS` / `SERVICE_BOOTSTRAP_TOKENS`）在 token-service
启动时 seed。服务数量多时两个列表难以维护（错位即拒绝启动），AI-PM 等上层
系统接入时要改两处长 env。

**用户裁决（2026-11-29）**：改用 JSON 文件——文件存在即用；文件不存在先
自动生成（含随机 secret）再执行 seed；`SERVICE_BOOTSTRAP_OWNERS` /
`SERVICE_BOOTSTRAP_TOKENS` 移除。

## 2. 设计

### 2.1 行为

- env `SERVICE_BOOTSTRAP_FILE`（文件路径）**未设置** → 内置 dev 默认值
  （`DEFAULT_DEV_BOOTSTRAP`，行为与现状的"两 env 全空"一致，仅 dev）。
- env 设置了路径：
  - **文件不存在** → 生成 JSON 文件（内容 = dev 默认的 7 个 owner +
    每个一随机 40 位 token，复用 `generate_token()` 同规格）→ 原子写入
    → 按文件内容 seed。日志只记路径与数量，**绝不打印 secret**。
  - **文件存在** → 读文件、校验、按内容 seed。
  - 任何校验失败（非法 JSON / 空 services / owner 重复或字符非法 /
    token 为空）→ 返回错误**拒绝启动**（fail-closed，与现状一致）。

### 2.2 JSON 结构

```json
{
  "services": [
    { "owner": "iam-service", "token": "..." },
    { "owner": "notification-service", "token": "..." },
    { "owner": "ai-pm", "token": "..." }
  ]
}
```

校验规则：owner 非空、去空白、唯一、匹配 `[a-zA-Z0-9_-]` 且 1..=64
（与 service-jwt grant 的 `validate_service_identity` 同规则，现有全部
owner 天然满足）；token 非空。

### 2.3 不变的部分

- 表结构与存储不变：`token_bootstrap_tokens`，`token_hash` 列当前存明文
  （列名预留 SHA-256，独立演进）。
- **按 owner 幂等**：已有的 owner 不覆盖——env 里改已 seed 过的值不生效、
  文件同理；轮换走管理面 `/v1/admin/bootstrap-tokens/{owner}/rotate`。
- 消费方协议不变：服务拿明文 secret 调 `POST /tokens/service-jwt` 换
  service-jwt；文件生成后由部署方把 secret 分发到各服务自己的 env。
- grant（audience 授权）不走此文件：`SYSTEM_GRANTS` 仍为代码内置，
  新授权走管理面（有审计）——安全边界不变。

### 2.4 迁移

- `infrastructure/lmms-dev/docker-compose.yml`：删除两个 CSV env 行
  （dev 默认值与现 .env 示例值完全相同，行为零变化）。
- `.env.example` / `.env.postgres.example`：删除两行，追加注释掉的
  `SERVICE_BOOTSTRAP_FILE=` 示例。
- 存量部署（用两个 CSV env 的）：升级后改用文件——首启自动生成 7 个
  owner 的随机 secret，再按需编辑文件追加业务服务（如 ai-pm）。
  已 seed 过的 owner 不受影响（幂等不覆盖）。

## 3. 测试计划

- 单元（`bootstrap_token.rs` tests）：JSON 解析（合法/非法 JSON/空
  services/重复 owner/非法字符/空 token）；生成（7 owner、token 40 位
  字母数字、可被解析回读、无重复）；生成→解析 roundtrip。
- 集成（`bootstrap_fresh_deploy_test`）：调用方迁移到新 API，dev 路径
  断言保持（seeded > 0、幂等再 seed = 0）。
- `cargo test -p token_service --lib` + 该集成 target 全绿；
  双方言 `cargo check`。

## 4. 不在范围

- token_hash 切 SHA-256（独立演进项）。
- 文件热重载/-watch（启动时一次性 seed，重启生效）。
- grant 的文件化/env 化（维持管理面 + 审计）。

## 5. 验证结果

提交 `6a41e919`（分支 `feat/service-bootstrap-json-seed`，自 main `c7f9be15`）。

- 单元：JSON 解析 6 用例（合法/trim/非法 JSON/空 services/重复 owner/
  非法字符+空 token）+ `validate_owner` 边界 + 生成→解析 roundtrip
  （7 owner、token 40 位字母数字、无重复）。
- 集成：`service_jwt_test` seed 3 用例（dev 默认值兜底+可换 service-jwt /
  幂等不覆盖 rotate 行 / 显式 pairs 写入）、`bootstrap_fresh_deploy_test`
  5 用例、`service_jwt_grant_test` 密钥来源解耦 1 用例——全部迁移到
  `seed_bootstrap_tokens` / `seed_pairs`。
- `cargo test -p token_service`（MySQL）**263/263 全绿**（连续两次全量）；
  `cargo clippy -p token_service --all-targets -- -D warnings` 干净。
- CSV env 代码路径与 dev compose/.env 两行已删除；无旧 API 残留（grep 零命中）。
