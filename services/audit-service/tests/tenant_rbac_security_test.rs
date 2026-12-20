//! WP-RELEASE-FIX-2 (TEN-P0-1) dual-dialect security tests for audit-service (MySQL & PostgreSQL).
//!
//! Covers:
//! 1. V002 migration idempotently adds `tenant_id` to all 4 audit tables.
//! 2. `SqlAuditEventStore::persist` persists `env.tenant_id`.
//! 3. Users without `AUD_LOG_READ` / `AUD_LOG_EXPORT` get 403 Forbidden.
//! 4. Single-tenant users only see & export their own tenant's operation/login logs (zero cross-tenant leakage).
//! 5. Single-tenant `admin` / `tenant_admin` cannot update global retention policy or trigger cleanup (403);
//!    only platform_admin (`tenant_id == 1 && ct == true`) succeeds (200).
//! 6. `page=0` does not underflow panic.

use audit_service::{
    db::ensure_schema,
    routes::{create_state, routes},
    store::{AuditEventStore, SqlAuditEventStore},
};
use axum::{
    body::{to_bytes, Body},
    http::{Method, Request, StatusCode},
};
use idevance_common_db::{db_execute, db_fetch_one, DbPool};
use idevance_common_event::Envelope;
use idevance_common_jwt::{sign_token, JWKSCache};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const TEST_PRIVATE_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_private.pem");
const TEST_PUBLIC_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_public.pem");

fn sign_user_jwt(
    sub: &str,
    tenant_id: i64,
    cross_tenant: bool,
    roles: &[&str],
    perms: &[&str],
) -> String {
    let now = chrono::Utc::now().timestamp();
    let claims = json!({
        "iss": "superpowers-token-service",
        "sub": sub,
        "aud": "coder-micro-services",
        "tid": tenant_id,
        "ct": cross_tenant,
        "roles": roles,
        "permissions": perms,
        "scope": "access",
        "jti": uuid::Uuid::new_v4().to_string(),
        "iat": now,
        "exp": now + 3600,
    });
    sign_token(TEST_PRIVATE_PEM, &claims, Duration::from_secs(3600)).expect("sign jwt")
}

async fn send_req(
    app: &axum::Router,
    method: Method,
    uri: &str,
    bearer: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {bearer}"));
    let req = if let Some(v) = body {
        builder = builder.header("Content-Type", "application/json");
        builder.body(Body::from(v.to_string())).unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    (st, String::from_utf8_lossy(&bytes).into_owned())
}

async fn run_audit_security_suite(pool: DbPool) {
    // Idempotent second ensure_schema must pass cleanly
    ensure_schema(&pool)
        .await
        .expect("idempotent ensure_schema");

    // 1. Verify SqlAuditEventStore::persist stores env.tenant_id (not hardcoded 1)
    let event_store = SqlAuditEventStore::new(pool.clone());
    let env = Envelope::new("iam-service", json!({"action": "role_changed"})).with_tenant_id("77");
    let event_id = env.event_id.to_string();
    event_store.persist(&env).await.expect("persist event");
    let (stored_tid,): (i64,) = db_fetch_one!(
        &pool,
        (i64,),
        "SELECT tenant_id FROM audit_events WHERE event_id = ?",
        &event_id
    )
    .expect("read back audit_events.tenant_id");
    assert_eq!(stored_tid, 77, "audit_events must persist env.tenant_id");

    // Seed operation logs and login logs in tenant 10 and tenant 20
    db_execute!(
        &pool,
        "INSERT INTO audit_operation_logs (tenant_id, user_id, action, resource, request_id) VALUES (?, ?, 'create', 'doc', 'req-t10')",
        10i64,
        "shared-uid"
    )
    .expect("seed op log t10");
    db_execute!(
        &pool,
        "INSERT INTO audit_operation_logs (tenant_id, user_id, action, resource, request_id) VALUES (?, ?, 'delete', 'secret', 'req-t20')",
        20i64,
        "shared-uid"
    )
    .expect("seed op log t20");
    db_execute!(
        &pool,
        "INSERT INTO audit_login_logs (tenant_id, user_id, username, success, ip_address, request_id) VALUES (?, ?, 'alice', true, '10.0.0.1', 'lreq-t10')",
        10i64,
        "shared-uid"
    )
    .expect("seed login log t10");
    db_execute!(
        &pool,
        "INSERT INTO audit_login_logs (tenant_id, user_id, username, success, ip_address, request_id) VALUES (?, ?, 'bob', true, '10.0.0.2', 'lreq-t20')",
        20i64,
        "shared-uid"
    )
    .expect("seed login log t20");

    let jwks = Arc::new(JWKSCache::from_pem(TEST_PUBLIC_PEM).expect("jwks"));
    let state = create_state(pool, jwks);
    let app = routes(state);

    // 2. Zero-perm user -> 403 on operation, login, compliance export, retention stats
    let zero_tok = sign_user_jwt("u-zero", 10, false, &["user"], &[]);
    for uri in [
        "/audit/operation",
        "/audit/login",
        "/audit/export/compliance/operation/json/shared-uid",
        "/audit/export/compliance/login/csv/shared-uid",
        "/audit/retention/stats",
    ] {
        let (st, _) = send_req(&app, Method::GET, uri, &zero_tok, None).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "zero-perm user must get 403 on {uri}"
        );
    }

    // 3. Tenant 10 reader (with AUD_LOG_READ, without AUD_LOG_EXPORT):
    //    - sees ONLY tenant 10 logs (zero tenant 20 leakage)
    //    - `page=0` safely clamped to 1 (no underflow panic)
    //    - compliance export -> 403
    let t10_reader = sign_user_jwt("u-t10", 10, false, &["tenant_admin"], &["AUD_LOG_READ"]);
    let (st, body) = send_req(
        &app,
        Method::GET,
        "/audit/operation?page=0&size=20",
        &t10_reader,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["total"], 1);
    assert_eq!(parsed["items"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["items"][0]["tenant_id"], 10);
    assert_eq!(parsed["items"][0]["request_id"], "req-t10");

    let (st, body) = send_req(&app, Method::GET, "/audit/login?page=0", &t10_reader, None).await;
    assert_eq!(st, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["total"], 1);
    assert_eq!(parsed["items"][0]["tenant_id"], 10);
    assert_eq!(parsed["items"][0]["username"], "alice");

    let (st, _) = send_req(
        &app,
        Method::GET,
        "/audit/export/compliance/operation/json/shared-uid",
        &t10_reader,
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "missing AUD_LOG_EXPORT must get 403"
    );

    // 4. Tenant 10 exporter (with AUD_LOG_EXPORT): exports ONLY tenant 10 rows for `shared-uid`
    let t10_exporter = sign_user_jwt(
        "u-t10-exp",
        10,
        false,
        &["admin"],
        &["AUD_LOG_READ", "AUD_LOG_EXPORT"],
    );
    let (st, body) = send_req(
        &app,
        Method::GET,
        "/audit/export/compliance/operation/json/shared-uid",
        &t10_exporter,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let exported: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert_eq!(exported.len(), 1);
    assert_eq!(exported[0]["tenant_id"], 10);

    // 5. Single-tenant `admin` CANNOT update global retention policy or trigger cleanup -> 403
    let (st, _) = send_req(
        &app,
        Method::PUT,
        "/audit/retention/policy",
        &t10_exporter,
        Some(json!({
            "hot_days": 30,
            "warm_days": 90,
            "cold_days": 180,
            "archive_enabled": true,
            "purge_enabled": true
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "tenant admin must NOT alter global retention policy"
    );

    let (st, _) = send_req(
        &app,
        Method::POST,
        "/audit/retention/cleanup",
        &t10_exporter,
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "tenant admin must NOT trigger global cleanup"
    );

    // 6. Trusted platform_admin (tenant 1, ct=true) sees both tenants and CAN update retention policy
    let pa_tok = sign_user_jwt(
        "root",
        1,
        true,
        &["platform_admin"],
        &["AUD_LOG_READ", "AUD_LOG_EXPORT"],
    );
    let (st, body) = send_req(&app, Method::GET, "/audit/operation", &pa_tok, None).await;
    assert_eq!(st, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["total"], 2, "platform_admin sees cross-tenant logs");

    let (st, _) = send_req(
        &app,
        Method::PUT,
        "/audit/retention/policy",
        &pa_tok,
        Some(json!({
            "hot_days": 30,
            "warm_days": 90,
            "cold_days": 180,
            "archive_enabled": true,
            "purge_enabled": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn mysql_audit_tenant_isolation_and_rbac() {
    let host = std::env::var("TEST_MYSQL_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = std::env::var("TEST_MYSQL_PORT").unwrap_or_else(|_| "33306".into());
    let db_name = format!(
        "test_audit_fix2_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let admin = sqlx::MySqlPool::connect(&format!("mysql://root@{host}:{port}/"))
        .await
        .expect("connect shared mysql");
    sqlx::query(&format!(
        "CREATE DATABASE `{db_name}` CHARACTER SET utf8mb4"
    ))
    .execute(&admin)
    .await
    .expect("create test db");
    admin.close().await;

    let pool =
        idevance_common_db::init_pool_with(&format!("mysql://root@{host}:{port}/{db_name}"), 5)
            .await
            .expect("connect audit mysql db");
    ensure_schema(&pool).await.expect("ensure audit schema");
    run_audit_security_suite(pool).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_audit_tenant_isolation_and_rbac() {
    let url = match std::env::var("TEST_PG_URL") {
        Ok(u) if !u.trim().is_empty() => u,
        _ => {
            eprintln!("[audit_fix2_pg] TEST_PG_URL not set — skipped");
            return;
        }
    };
    let db_name = format!(
        "test_audit_fix2_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let admin = sqlx::PgPool::connect(&url).await.expect("connect pg admin");
    sqlx::query(&format!("CREATE DATABASE \"{db_name}\""))
        .execute(&admin)
        .await
        .expect("create pg test db");
    admin.close().await;

    let (base, _) = url.rsplit_once('/').expect("TEST_PG_URL /db");
    let pool = idevance_common_db::init_pool_with(&format!("{base}/{db_name}"), 5)
        .await
        .expect("connect pg test db");
    ensure_schema(&pool)
        .await
        .expect("ensure audit schema on pg");
    run_audit_security_suite(pool).await;
}
