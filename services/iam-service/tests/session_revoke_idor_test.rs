//! WP-IAM-SECURITY-01 FIX-B negative security integration tests (MySQL & PostgreSQL).
//!
//! Covers IAM-P0-3 (Session revocation IDOR):
//! 1. Same-tenant other user revoking target's session -> 403 Forbidden (session stays active)
//! 2. Cross-tenant user revoking target's session -> 403 Forbidden (session stays active)
//! 3. Revoking nonexistent session -> 404 Not Found
//! 4. Owner revoking own session -> 204 No Content (session marked revoked)

mod common;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use idevance_common_cache::MemoryCache;
use idevance_common_db::{db_execute, db_fetch_one, DbPool};
use idevance_common_event::MySqlOutboxRepo;
use idevance_common_jwt::{sign_token, JWKSCache, ServiceJwtCache, ServiceJwtConfig};
use iam_service::{
    config::{AppConfig, Config, ConsulConfig, DatabaseConfig, JwtConfig, RedisConfig},
    dto::CreateTenantRequest,
    routes::build_router,
    service::{TenantService, TokenForwardClient},
    state::AppState,
};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const TEST_PRIVATE_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_private.pem");
const TEST_PUBLIC_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_public.pem");

fn make_state(db: DbPool, url: String) -> AppState {
    let config = Config {
        smtp: Default::default(),
        public: Default::default(),
        app: AppConfig {
            name: "iam-service".into(),
            host: "0.0.0.0".into(),
            port: 8081,
        },
        database: DatabaseConfig {
            url,
            max_connections: 5,
            min_connections: 1,
        },
        redis: RedisConfig {
            url: "redis://127.0.0.1:0".into(),
            ttl_sec: 86400,
            prefix: "superpowers:".into(),
        },
        jwt: JwtConfig {
            private_key_path: "/dev/null".into(),
            public_key_path: "/dev/null".into(),
            access_token_ttl_minutes: 15,
            refresh_token_ttl_days: 7,
        },
        consul: ConsulConfig {
            host: "consul".into(),
            port: 8500,
            service_name: "iam-service".into(),
        },
    };
    let outbox_repo = Arc::new(MySqlOutboxRepo::new(db.clone()));
    let jwks = Arc::new(JWKSCache::from_pem(TEST_PUBLIC_PEM).expect("public pem"));
    let svc_jwt = Arc::new(ServiceJwtCache::new(
        ServiceJwtConfig {
            token_service_url: "http://placeholder".into(),
            bootstrap_token: "test-bt".into(),
            caller_service_name: "iam-service".into(),
            caller_tenant: 1,
            refresh_skew: Duration::from_secs(60),
            request_timeout: Duration::from_secs(5),
        },
        reqwest::Client::new(),
        String::new(),
    ));
    let forward = Arc::new(TokenForwardClient::new(
        svc_jwt.clone(),
        "http://placeholder".into(),
    ));
    AppState::new(
        db,
        MemoryCache::new(1024),
        config,
        None,
        outbox_repo,
        jwks,
        svc_jwt,
        forward,
    )
}

fn sign_user_jwt(user_id: &str, tenant_id: i64) -> String {
    let now = chrono::Utc::now().timestamp();
    let claims = json!({
        "iss": "superpowers-token-service",
        "sub": user_id,
        "username": user_id,
        "tid": tenant_id,
        "ct": false,
        "roles": ["user"],
        "permissions": [],
        "scope": "access",
        "jti": uuid::Uuid::new_v4().to_string(),
        "iat": now,
        "exp": now + 3600,
    });
    sign_token(TEST_PRIVATE_PEM, &claims, Duration::from_secs(3600)).expect("sign jwt")
}

async fn delete_session(app: &axum::Router, session_id: &str, bearer: &str) -> StatusCode {
    let req = Request::builder()
        .method(Method::DELETE)
        .uri(format!("/iam/auth/sessions/{session_id}"))
        .header("Authorization", format!("Bearer {bearer}"))
        .body(Body::empty())
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

async fn run_session_idor_suite(db: DbPool, url: String) {
    let state = make_state(db.clone(), url);
    let app = build_router(state.clone());

    let tenant_svc = TenantService::new(state.clone());
    let t1 = tenant_svc
        .register(CreateTenantRequest {
            tenant_slug: "idor-t1".into(),
            display_name: "IDOR T1".into(),
            admin_username: "victim_user".into(),
            admin_password: "Password123!".into(),
            admin_email: None,
        })
        .await
        .expect("register t1");
    let t2 = tenant_svc
        .register(CreateTenantRequest {
            tenant_slug: "idor-t2".into(),
            display_name: "IDOR T2".into(),
            admin_username: "other_tenant_attacker".into(),
            admin_password: "Password123!".into(),
            admin_email: None,
        })
        .await
        .expect("register t2");

    // Seed a second user in tenant 1 (same-tenant attacker)
    let same_tenant_attacker = "attacker-t1-user";
    db_execute!(
        &db,
        "INSERT INTO iam_users (id, tenant_id, username, nickname, password_hash, salt, status, email_verified, phone_verified, created_at, updated_at) \
         VALUES (?, ?, 't1_attacker', 't1_attacker', 'hash', 'salt', 'active', false, false, NOW(), NOW())",
        same_tenant_attacker,
        t1.tenant_id
    )
    .expect("seed same-tenant attacker");

    // Seed a live refresh session belonging to t1.admin_user_id
    let victim_session_id = "sess-victim-001";
    let expires_at = chrono::Utc::now() + chrono::Duration::days(7);
    db_execute!(
        &db,
        "INSERT INTO iam_refresh_tokens (id, user_id, token_hash, expires_at, client_ip, user_agent, revoked, created_at, updated_at) \
         VALUES (?, ?, 'hash-victim-001', ?, '127.0.0.1', 'test-agent', FALSE, NOW(), NOW())",
        victim_session_id,
        &t1.admin_user_id,
        expires_at
    )
    .expect("seed victim session");

    // 1. Same-tenant attacker tries to revoke victim's session -> 403
    let st = delete_session(
        &app,
        victim_session_id,
        &sign_user_jwt(same_tenant_attacker, t1.tenant_id),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "same-tenant cross-user revoke must be 403"
    );

    // 2. Cross-tenant attacker tries to revoke victim's session -> 403
    let st = delete_session(
        &app,
        victim_session_id,
        &sign_user_jwt(&t2.admin_user_id, t2.tenant_id),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "cross-tenant revoke must be 403");

    // 3. Forged tenant_id mismatch (even with matching user_id in wrong tenant) -> 403
    let st = delete_session(
        &app,
        victim_session_id,
        &sign_user_jwt(&t1.admin_user_id, t2.tenant_id),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "mismatched tenant_id must be 403"
    );

    // Verify victim's session is STILL unrevoked
    let (revoked,): (bool,) = db_fetch_one!(
        &db,
        (bool,),
        "SELECT revoked FROM iam_refresh_tokens WHERE id = ?",
        victim_session_id
    )
    .expect("check revoked flag");
    assert!(
        !revoked,
        "victim session must remain unrevoked after rejected attacks"
    );

    // 4. Nonexistent session -> 404
    let st = delete_session(
        &app,
        "sess-does-not-exist",
        &sign_user_jwt(&t1.admin_user_id, t1.tenant_id),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "nonexistent session must return 404"
    );

    // 5. Legitimate owner revokes own session -> 204
    let st = delete_session(
        &app,
        victim_session_id,
        &sign_user_jwt(&t1.admin_user_id, t1.tenant_id),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::NO_CONTENT,
        "owner revoking own session must succeed"
    );

    let (revoked,): (bool,) = db_fetch_one!(
        &db,
        (bool,),
        "SELECT revoked FROM iam_refresh_tokens WHERE id = ?",
        victim_session_id
    )
    .expect("check revoked flag after owner delete");
    assert!(revoked, "owner session must now be marked revoked");
}

#[tokio::test]
async fn mysql_session_revoke_idor_blocked() {
    let mysql = common::spawn_mysql().await;
    run_session_idor_suite(DbPool::from(mysql.pool), mysql.url).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_session_revoke_idor_blocked() {
    let url = match std::env::var("TEST_PG_URL") {
        Ok(u) if !u.trim().is_empty() => u,
        _ => {
            eprintln!("[fix_b_pg] TEST_PG_URL not set — skipped");
            return;
        }
    };
    let db_name = format!(
        "test_iam_fixb_{}_{}",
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
    let test_url = format!("{base}/{db_name}");
    let pool = idevance_common_db::init_pool_with(&test_url, 5)
        .await
        .expect("connect pg test db");
    iam_service::db::ensure_schema(&pool)
        .await
        .expect("ensure iam schema on pg");

    run_session_idor_suite(pool, test_url).await;
}
