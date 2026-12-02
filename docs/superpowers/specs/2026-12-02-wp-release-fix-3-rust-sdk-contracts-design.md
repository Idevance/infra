# WP-RELEASE-FIX-3 设计规格：全部 6 个 Rust SDK 契约修复与真服务 DTO 对齐

- **日期**：2026-12-02
- **覆盖缺陷**：`SDK-P0-1`、`SDK-P0-2` 及 6 个 Rust SDK 的 P1/P2 契约问题

## 1. 目标

1. `digua_file_sdk`（`SDK-P0-1` + P1）：
   - `FileInfo.tenant_id` 从 `String` 修正为 `i64`（与 `services/file-service/src/models/file_info.rs:18` 精确对齐）。
   - 新增 `delete_file(&self, id: &str)`（`DELETE /file/{id}`）。
   - `parse_disposition_filename` 优先解析 RFC 5987 `filename*=` 再回退 `filename=`。
   - `bytes_http` 设置显式连接超时与请求超时。
2. `digua_token_sdk`（`SDK-P0-2` + P1）：
   - `ApiKeySummary` 字段与 `services/token-service/src/routes/api_key.rs:51-60` 精确对齐（`id`、`name`、`permissions`、`status`、`user_id`、`expires_at`、`created_at`）。
   - `CreateApiKeyRequest` 补齐 `user_id`、`expires_at`。
   - 新增 `ServiceJwtRequest`/`ServiceJwtResponse` 与 `mint_service_jwt`（`POST /tokens/service-jwt`）。
   - 修正 `lib.rs` 鉴权说明文档。
3. `digua_http_client`（P1）：
   - 默认 `token_endpoint` 修正为 `http://token-service:8082/tokens/access`。
   - `ServiceTokenCache` 使用 `checked_sub` 防止 `refresh_skew > expires_in` 触发 `Instant` 减法 panic。
   - `ClientCredentialsFetcher` 使用 `classify_status_error` 正确区分 5xx/429 与 401/403 Auth 错误。
4. `digua_iam_sdk`（P1）：
   - `IamClient::login` 与新增 `login_with_tenant` 使用动态 `Arc<RwLock<Option<String>>>` 存储 Bearer，`refresh()` 成功后自动更新后续请求的 Bearer Token。
   - 修正 `lib.rs` 文档移除不存在的 `with_credential`。
5. `digua_audit_sdk`（P1）：
   - 修正 `lib.rs` 文档示例与测试 `page(1)`，且 `.page(v)` 保护 `v.max(1)` 避免传 `0`。
6. `digua_notification_sdk`（P1）：
   - 新增 `mark_read(id)`（`POST /v1/notification/announcements/{id}/read`）与 `mark_all_read()`（`POST /v1/notification/announcements/read-all`）。
