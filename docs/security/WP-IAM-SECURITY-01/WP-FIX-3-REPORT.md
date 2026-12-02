# WP-RELEASE-FIX-3 实施报告 — 全部 6 个 Rust SDK 契约修复

- **分支**：`fix/wp-release-fix-3-rust-sdks`（base: `github/main` @ `8eec27f4`）
- **覆盖缺陷**：`SDK-P0-1`、`SDK-P0-2` 及 6 个 Rust SDK 的 P1 契约缺口
- **设计规格**：`docs/superpowers/specs/2026-12-02-wp-release-fix-3-rust-sdk-contracts-design.md`

## 1. 修复汇总

| SDK | 关键修复 |
| --- | --- |
| `digua_file_sdk` | `FileInfo.tenant_id: i64`（修复 P0 反序列化全量崩溃）；新增 `delete_file`；RFC 5987 `filename*=` 优先解析中文文件名；`bytes_http` 设置显式 connect/request 超时 |
| `digua_token_sdk` | `ApiKeySummary` 字段与真实服务端完全对齐（`id`/`user_id`/`expires_at`/`created_at`）；`CreateApiKeyRequest` 补 `user_id`/`expires_at`；新增 `mint_service_jwt`（`POST /tokens/service-jwt`）；修正 `lib.rs` 认证说明 |
| `digua_http_client` | 默认 `token_endpoint` 改为 `http://token-service:8082/tokens/access`；`ServiceTokenCache` 改用 `checked_sub` 消除 `Instant` 减法 panic；`ClientCredentialsFetcher` 改用 `classify_status_error` 避免 5xx/429 误判为 Auth |
| `digua_iam_sdk` | 新增 `login_with_tenant` 支持 `tenant_slug`；`login`/`login_with_tenant` 持有动态 `RwLock` bearer，`refresh()` 成功后自动切换；修正 `lib.rs` 文档 |
| `digua_audit_sdk` | 修正 `lib.rs` 示例与 `client_test.rs` `page(1)` |
| `digua_notification_sdk` | 新增 `mark_read(id)` 与 `mark_all_read()`（对齐 `{ok, changed}`） |
