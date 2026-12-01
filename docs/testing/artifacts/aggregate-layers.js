#!/usr/bin/env node
'use strict';

// WP-0: aggregate per-target measurements by L1-L5 layer.
// Mapping source: docs/testing/artifacts/classification-notes/*.md (code-read verdicts).
// Usage: node docs/testing/artifacts/aggregate-layers.js
const fs = require('node:fs');
const path = require('node:path');

const layerOf = {
  // libs
  'digua_authz/perm_probe': 'L1', 'digua_authz/verify_aud_test': 'L4',
  'digua_common/password_test': 'L1',
  'digua_common_cache/blacklist_service_test': 'L2', 'digua_common_cache/cache_test': 'L1',
  'digua_common_cache/shared_redis_cache_test': 'L4', 'digua_common_cache/tiered_cache_test': 'L2',
  'digua_common_config/config_test': 'L1', 'digua_common_config/hot_config_test': 'L1', 'digua_common_config/provider_test': 'L4',
  'digua_common_consul/registration': 'L4',
  'digua_common_crypto/crypto_test': 'L1',
  'digua_common_db/dbpool_test': 'L3', 'digua_common_db/dialect_test': 'L1', 'digua_common_db/pg_migration_test': 'L3',
  'digua_common_db/pg_test': 'L3', 'digua_common_db/query_macro_test': 'L3', 'digua_common_db/scope_test': 'L1',
  'digua_common_db/sql_render_test': 'L1', 'digua_common_db/sqlite_fixture_test': 'L3',
  'digua_common_error/error_test': 'L1',
  'digua_common_event/consumer_redelivery': 'L4', 'digua_common_event/enqueue_trace_id_test': 'L1',
  'digua_common_event/enqueue_writes_trace_id_to_db': 'L3', 'digua_common_event/ephemeral_subscribe': 'L4',
  'digua_common_event/error_classes': 'L1', 'digua_common_event/event_trait': 'L1',
  'digua_common_event/events_codegen': 'L1', 'digua_common_event/outbox_pg_test': 'L3',
  'digua_common_event/outbox_repo': 'L3', 'digua_common_event/outbox_sql_test': 'L1',
  'digua_common_event/perm_epoch': 'L3', 'digua_common_event/rabbit_integration': 'L4',
  'digua_common_health/health_test': 'L4',
  'digua_common_http/http_test': 'L1', 'digua_common_http/resilient_test': 'L4', 'digua_common_http/resilient_streaming_test': 'L4',
  'digua_common_jwt/cache_test': 'L1', 'digua_common_jwt/service_jwt_test': 'L4', 'digua_common_jwt/verify_test': 'L1',
  'digua_common_log/audit_test': 'L2', 'digua_common_log/log_test': 'L1',
  'digua_common_ratelimit/unit_test': 'L1',
  'digua_common_telemetry/current_trace_id_test': 'L1',
  'digua_common_telemetry_axum/access_log_trace_id': 'L4',
  'digua_common_validator/validator_test': 'L1',
  'digua_jwt_ctx/extractor_test': 'L4', 'digua_jwt_ctx/from_token_test': 'L1', 'digua_jwt_ctx/principal_tenant_test': 'L1',
  'digua_jwt_ctx/principal_test': 'L1', 'digua_jwt_ctx/scope_test': 'L1',
  // token-service
  'token_service/swagger_test': 'L1', 'token_service/issuer_test': 'L1',
  'token_service/oauth_client_test': 'L3', 'token_service/revoke_test': 'L3', 'token_service/refresh_marker_test': 'L3',
  'token_service/auth_code_test': 'L3', 'token_service/migration_marker_test': 'L3',
  'token_service/mysql_grant_unique_test': 'L3', 'token_service/pg_grant_unique_test': 'L3',
  'token_service/pg_roundtrip_test': 'L3', 'token_service/bootstrap_v008_concurrency_test': 'L3',
  'token_service/bootstrap_v008_concurrency_pg_test': 'L3', 'token_service/bootstrap_seed_config_test': 'L3',
  'token_service/integration_test': 'L4', 'token_service/api_key_test': 'L4', 'token_service/api_key_auth_test': 'L4',
  'token_service/client_credentials_test': 'L4', 'token_service/resource_token_auth_test': 'L4',
  'token_service/service_jwt_test': 'L4', 'token_service/service_jwt_grant_test': 'L4',
  'token_service/service_jwt_grant_admin_test': 'L4', 'token_service/bootstrap_token_admin_test': 'L4',
  'token_service/bootstrap_token_admin_pg_test': 'L4', 'token_service/bootstrap_token_web_test': 'L4',
  'token_service/bootstrap_fresh_deploy_test': 'L4', 'token_service/bootstrap_digest_auth_test': 'L4',
  'token_service/consumer_grant_matrix_test': 'L4', 'token_service/ensure_grants_atomicity_test': 'L4',
  'token_service/service_jwt_grant_atomicity_test': 'L4', 'token_service/refresh_tenant_binding_test': 'L4',
  // api-gateway
  'api_gateway/blacklist_key_test': 'L1', 'api_gateway/middleware_test': 'L1', 'api_gateway/template_test': 'L1',
  'api_gateway/rate_limit_test': 'L1', 'api_gateway/routes_loader_test': 'L1', 'api_gateway/jwt_test': 'L1',
  'api_gateway/integration_test': 'L2', 'api_gateway/tracing_mw_test': 'L4', 'api_gateway/resilience_test': 'L4',
  'api_gateway/router_streaming_test': 'L4', 'api_gateway/blacklist_test': 'L4',
  // iam
  'iam_service/change_password_test': 'L1', 'iam_service/swagger_test': 'L1', 'iam_service/integration_test': 'L1',
  'iam_service/outbox_archive_test': 'L3', 'iam_service/pg_roundtrip_test': 'L3',
  'iam_service/bootstrap_migration_recovery_test': 'L3', 'iam_service/permission_create_test': 'L3',
  'iam_service/bootstrap_test': 'L4', 'iam_service/bootstrap_pg_test': 'L4',
  'iam_service/internal_membership_test': 'L4', 'iam_service/internal_users_test': 'L4',
  'iam_service/permission_changed_test': 'L4', 'iam_service/user_roles_assign_test': 'L4',
  'iam_service/tenant_register_test': 'L4', 'iam_service/tenant_isolation_test': 'L4', 'iam_service/tenant_hardening_test': 'L4',
  // audit
  'audit_service/models_test': 'L1', 'audit_service/pg_roundtrip_test': 'L3', 'audit_service/login_risk_test': 'L4',
  // file
  'file_service/error_codes_test': 'L1', 'file_service/models_test': 'L1', 'file_service/local_storage_test': 'L1',
  'file_service/pg_roundtrip_test': 'L3', 'file_service/pg_correctness_test': 'L4',
  'file_service/query_files_test': 'L4', 'file_service/tenant_isolation_test': 'L4', 'file_service/upload_hash_test': 'L4',
  // notification
  'notification_service/recipient_resolver_test': 'L1', 'notification_service/rate_limit_config_test': 'L1',
  'notification_service/iam_client_test': 'L2', 'notification_service/integration_test': 'L3',
  'notification_service/announcement_publish_test': 'L3', 'notification_service/announcement_recipient_test': 'L3',
  'notification_service/membership_projection_test': 'L3', 'notification_service/announcement_tenant_security_test': 'L3',
  'notification_service/welcome_consumer_test': 'L3', 'notification_service/pg_roundtrip_test': 'L3',
  'notification_service/rest_handler_test': 'L4',
  // prue
  'prue_backend/menu_config_model_test': 'L1', 'prue_backend/menu_config_service_test': 'L2', 'prue_backend/pg_roundtrip_test': 'L3',
  // sdk
  'digua_http_client/classify_status_test': 'L1', 'digua_http_client/cache_test': 'L2',
  'digua_http_client/client_test': 'L2', 'digua_http_client/sdk_base_test': 'L2',
  'digua_http_client/integration_test': 'L4', 'digua_http_client/transport_test': 'L4',
  'digua_iam_sdk/client_test': 'L4', 'digua_token_sdk/client_test': 'L4', 'digua_audit_sdk/client_test': 'L4',
  'digua_file_sdk/client_test': 'L4', 'digua_notification_sdk/client_test': 'L4',
};

const all = JSON.parse(fs.readFileSync(path.join(__dirname, 'execution-baseline-ALL.json'), 'utf8'));
const layers = {};
const unclassified = [];
for (const r of all.rows) {
  if (r.pass !== 1) continue;
  const key = r.pkg + '/' + r.target;
  const layer = layerOf[key] || (r.flavor === 'lib' || r.flavor === 'bin' ? 'L1' : null);
  if (!layer) { unclassified.push(key); continue; }
  const arm = r.pg_arm ? '/pg' : '';
  const bucket = (layers[layer + arm] = layers[layer + arm] || { targets: 0, ms: 0, passed: 0, failed: 0, ignored: 0 });
  bucket.targets += 1;
  bucket.ms += r.elapsed_ms;
  bucket.passed += r.passed || 0;
  bucket.failed += r.failed || 0;
  bucket.ignored += r.ignored || 0;
}
for (const k of Object.keys(layers).sort()) {
  const b = layers[k];
  process.stdout.write(`${k}: targets=${b.targets} wall=${(b.ms / 1000).toFixed(1)}s passed=${b.passed} failed=${b.failed} ignored=${b.ignored}\n`);
}
if (unclassified.length) process.stdout.write('UNCLASSIFIED: ' + unclassified.join(', ') + '\n');
fs.writeFileSync(path.join(__dirname, 'layer-aggregate.json'), JSON.stringify({ generated_at: new Date().toISOString(), layers, unclassified }, null, 2) + '\n');
