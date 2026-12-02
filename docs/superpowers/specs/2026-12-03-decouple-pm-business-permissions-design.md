# 解耦 LMMS 与上层业务（AI-PM）权限字典设计（方案 A）

- 日期：2026-12-03
- 裁决：方案 A（权限归位解耦）

## 1. 问题与目标

此前 `contracts/permissions.yaml` 与 `iam-service` `V013` 迁移硬编码了 13 个 `PM_*` 业务权限码，导致上层业务（`ai-pm`）每新增业务能力或 MCP 工具权限都需要修改并重编 LMMS。

目标：将 LMMS 收敛为**与具体业务系统无关的通用平台基座**：
- LMMS 仅定义并维护平台自身 57 个基础权限码（`IAM_*`、`CFG_*`、`AUD_*`、`NTF_*`、`FILE_*`、`SYS_*`、`TOKEN_*`）。
- 上层业务（如 `ai-pm`）的项目/资源权限与 MCP 执行端权限全部由业务系统自身管治（不再写入 LMMS 静态契约）；如业务侧确实需要把权限放进 LMMS 角色页，仍可通过运行期 `POST /v1/iam/permissions` 动态注册，不需改动或重编 LMMS。

## 2. 变更范围

1. `contracts/permissions.yaml`：移除 13 个 `PM_*` 条目（70 → 57），运行 `node scripts/contracts-gen.js` 同步生成 `libs/authz/src/perms.rs` 与 `packages/contracts/src/permissions.ts`。
2. `services/iam-service/migrations/{mysql,postgres}/V013__seed_contract_permissions.sql`：同步移除 13 个 `PM_*` 种子行与角色绑定（`platform_admin` 57 项、`tenant_admin` 44 项）。
3. `services/iam-service/tests/permissions_integrity_fix_d_test.rs` 与 `services/token-service/tests/*`：更新数量断言为 57 并替换测试夹具中的 `PM_MCP_*` 示例为平台权限码。
4. `docs-site/platform-user-guide/11-ai-pm-integration.md`：更新 §11.6，写明 L1（LMMS 57 个平台基座权限）与 L2/L3（AI-PM 自管项目/MCP 权限与人类业务审批）的解耦边界。
