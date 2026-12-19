//! WP-IAM-SECURITY-01 FIX-C (IAM-P0-5 & IAM-P0-8) Token Service negative security tests.
//!
//! Covers:
//! - #7 Access token submitted to POST /tokens/refresh -> 401
//! - #8 Service JWT submitted to POST /tokens/refresh -> 401
//! - #9 Reusing old refresh token (sequential + concurrent) -> atomic 401 (InMemory, MySQL, PostgreSQL)
//! - #10 Store unavailable during refresh replay / revocation check -> 503 fail-closed
//! - #17 Revoke authentication & authorization (anonymous 401, cross-user 403, self/admin 200),
//!   revocation takes effect on both `/tokens/refresh` (401) and shared gateway blacklist (`is_revoked == true`),
//!   and missing/failing blacklist fails closed (503).

mod common;

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Json,
};
use idevance_common_cache::{MemoryCache, TokenBlacklistService};
use idevance_common_jwt::sign_token;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use token_service::{
    db::DbPool,
    models::oauth_client::Client,
    store::{
        in_memory::{InMemoryOAuthClientStore, InMemoryTokenStore},
        OAuthClientStore, SqlOAuthClientStore, SqlTokenStore, TokenStore,
    },
    TokenIssuer, TokenServerState,
};
use tower::ServiceExt;

use common::TEST_PRIVATE_PEM;

async fn spawn_mock_iam(response_body: Value) -> String {
    let app = axum::Router::new().route(
        "/internal/users/{user_id}/claims",
        axum::routing::get(move || async move { Json(response_body.clone()) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

fn build_router(state: TokenServerState) -> axum::Router {
    axum::Router::new()
        .route(
            "/tokens/refresh",
            axum::routing::post(token_service::routes::refresh::handle_refresh),
        )
        .route(
            "/tokens/revoke",
            axum::routing::post(token_service::routes::revoke::handle_revoke),
        )
        .with_state(state)
}

fn active_client(client_id: &str) -> Client {
    Client {
        client_id: client_id.into(),
        client_secret_hash: token_service::secret::hash_client_secret("sec-123"),
        name: "Test Client".into(),
        permissions: vec![],
        grant_types: vec!["authorization_code".into(), "refresh_token".into()],
        access_token_ttl_sec: 900,
        refresh_token_ttl_sec: 86400,
        status: "active".into(),
        user_id: Some("u-1".into()),
        expires_at: None,
    }
}

async fn post_refresh(app: &axum::Router, client_id: &str, token: &str) -> StatusCode {
    let req = Request::builder()
        .method("POST")
        .uri("/tokens/refresh")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "refresh_token": token,
                "client_id": client_id,
                "client_secret": "sec-123",
            })
            .to_string(),
        ))
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

async fn post_revoke(
    app: &axum::Router,
    bearer: Option<&str>,
    jti: &str,
    expires_in: i64,
) -> StatusCode {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/tokens/revoke")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(tok) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let req = builder
        .body(Body::from(
            json!({"token_jti": jti, "expires_in": expires_in}).to_string(),
        ))
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

#[tokio::test]
async fn inmemory_token_confusion_replay_fail_closed_and_revoke_chain() {
    let token_store = Arc::new(InMemoryTokenStore::default());
    let client_store = Arc::new(InMemoryOAuthClientStore::new());
    client_store.insert(&active_client("cid-1")).await.unwrap();

    // Disabled client & no-refresh-grant client
    let mut disabled = active_client("cid-disabled");
    disabled.status = "disabled".into();
    client_store.insert(&disabled).await.unwrap();

    let mut no_refresh = active_client("cid-no-refresh");
    no_refresh.grant_types = vec!["client_credentials".into()];
    client_store.insert(&no_refresh).await.unwrap();

    let mut state = common::build_state_with_stores(
        common::inert_pool(),
        vec!["ops-admin-svc"],
        vec![],
        token_store.clone(),
        client_store.clone(),
    );
    state.user_service_url =
        spawn_mock_iam(json!({"tid": 7, "roles": ["user"], "permissions": []})).await;
    let shared_blacklist =
        TokenBlacklistService::new(Arc::new(MemoryCache::new(1024)), "superpowers:");
    state.blacklist = Some(shared_blacklist.clone());

    let app = build_router(state.clone());
    let issuer = TokenIssuer::new(TEST_PRIVATE_PEM, "test-issuer").unwrap();

    // #7 Access token submitted to /tokens/refresh -> 401
    let access_tok = issuer
        .issue_access_token("u-1", "cid-1", Some("auth_code"), json!({"tid": 7}), 900)
        .unwrap();
    assert_eq!(
        post_refresh(&app, "cid-1", &access_tok).await,
        StatusCode::UNAUTHORIZED,
        "access token must NOT be accepted at /tokens/refresh"
    );

    // #8 Service JWT (even with positive tid and matching issuer) submitted to /tokens/refresh -> 401
    let now = chrono::Utc::now().timestamp();
    let svc_tok = sign_token(
        TEST_PRIVATE_PEM,
        &json!({
            "iss": "test-issuer",
            "sub": "iam-service",
            "aud": "token-service",
            "tid": 7,
            "jti": "svc-jti-1",
            "roles": ["service"],
            "purpose": "service",
            "iat": now,
            "exp": now + 600,
        }),
        Duration::from_secs(600),
    )
    .unwrap();
    assert_eq!(
        post_refresh(&app, "cid-1", &svc_tok).await,
        StatusCode::UNAUTHORIZED,
        "service JWT must NOT be accepted at /tokens/refresh"
    );

    // Valid refresh token
    let (rt1, _) = issuer
        .issue_refresh_token("u-1", 7, Some("auth_code"), 3600)
        .unwrap();

    // Disabled client -> 401; client without refresh_token grant -> 403
    assert_eq!(
        post_refresh(&app, "cid-disabled", &rt1).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_refresh(&app, "cid-no-refresh", &rt1).await,
        StatusCode::FORBIDDEN
    );

    // #10 Store outage during refresh -> 503 fail-closed (never silently succeeds)
    token_store.set_forced_error(Some("simulated db outage".into()));
    assert_eq!(
        post_refresh(&app, "cid-1", &rt1).await,
        StatusCode::SERVICE_UNAVAILABLE,
        "store outage must fail closed (503) during refresh"
    );
    token_store.set_forced_error(None);

    // #9 First use succeeds (200), immediate replay fails atomically (401)
    assert_eq!(post_refresh(&app, "cid-1", &rt1).await, StatusCode::OK);
    assert_eq!(
        post_refresh(&app, "cid-1", &rt1).await,
        StatusCode::UNAUTHORIZED,
        "replaying consumed refresh token must return 401"
    );

    // Concurrent replay race: only 1 winner out of 2
    let (rt_race, _) = issuer
        .issue_refresh_token("u-1", 7, Some("auth_code"), 3600)
        .unwrap();
    let (s1, s2) = tokio::join!(
        post_refresh(&app, "cid-1", &rt_race),
        post_refresh(&app, "cid-1", &rt_race)
    );
    let ok_count = [s1, s2].iter().filter(|&&s| s == StatusCode::OK).count();
    let unauth_count = [s1, s2]
        .iter()
        .filter(|&&s| s == StatusCode::UNAUTHORIZED)
        .count();
    assert_eq!(ok_count, 1, "exactly one concurrent refresh must win");
    assert_eq!(
        unauth_count, 1,
        "concurrent replay must be rejected with 401"
    );

    // #17 Revoke authz + propagation to both DB (refresh blocked) and shared gateway blacklist
    let (rt_to_revoke, _) = issuer
        .issue_refresh_token("u-1", 7, Some("auth_code"), 3600)
        .unwrap();
    // Decode jti from rt_to_revoke payload
    let parts: Vec<&str> = rt_to_revoke.split('.').collect();
    use base64::Engine;
    let payload_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(parts[1])
        .unwrap();
    let payload_json: Value = serde_json::from_slice(&payload_bytes).unwrap();
    let rt_jti = payload_json["jti"].as_str().unwrap().to_string();

    // Anonymous revoke -> 401
    assert_eq!(
        post_revoke(&app, None, &rt_jti, 3600).await,
        StatusCode::UNAUTHORIZED,
        "anonymous /tokens/revoke must be rejected with 401"
    );

    // Normal user revoking someone else's jti -> 403
    let other_user_tok = sign_token(
        TEST_PRIVATE_PEM,
        &json!({
            "iss": "test-issuer",
            "sub": "u-2",
            "tid": 7,
            "scope": "access",
            "jti": "jti-other-user",
            "roles": ["user"],
            "iat": now,
            "exp": now + 600,
        }),
        Duration::from_secs(600),
    )
    .unwrap();
    assert_eq!(
        post_revoke(&app, Some(&other_user_tok), &rt_jti, 3600).await,
        StatusCode::FORBIDDEN,
        "normal user must NOT revoke another token's jti"
    );

    // Self-revocation of own jti -> 200, and shared gateway blacklist immediately marks it revoked
    assert_eq!(
        post_revoke(&app, Some(&other_user_tok), "jti-other-user", 3600).await,
        StatusCode::OK
    );
    assert!(
        shared_blacklist.is_revoked("jti-other-user").await.unwrap(),
        "self-revoked jti must be present in shared gateway blacklist"
    );

    // Platform admin revoking rt_jti -> 200, blocks both /tokens/refresh (401) and gateway blacklist
    let platform_admin_tok = sign_token(
        TEST_PRIVATE_PEM,
        &json!({
            "iss": "test-issuer",
            "sub": "root",
            "tid": 1,
            "ct": true,
            "scope": "access",
            "jti": "jti-platform-admin",
            "roles": ["platform_admin"],
            "iat": now,
            "exp": now + 600,
        }),
        Duration::from_secs(600),
    )
    .unwrap();
    assert_eq!(
        post_revoke(&app, Some(&platform_admin_tok), &rt_jti, 3600).await,
        StatusCode::OK
    );
    assert!(shared_blacklist.is_revoked(&rt_jti).await.unwrap());
    assert_eq!(
        post_refresh(&app, "cid-1", &rt_to_revoke).await,
        StatusCode::UNAUTHORIZED,
        "revoked refresh token must be rejected at /tokens/refresh"
    );

    // Missing blacklist backend -> 503 fail-closed
    let mut no_bl_state = state.clone();
    no_bl_state.blacklist = None;
    let no_bl_app = build_router(no_bl_state);
    assert_eq!(
        post_revoke(&no_bl_app, Some(&platform_admin_tok), "jti-any", 600).await,
        StatusCode::SERVICE_UNAVAILABLE,
        "/tokens/revoke without blacklist backend must fail closed (503)"
    );
}

async fn run_sql_atomic_replay_suite(pool: DbPool) {
    let store = SqlTokenStore::new(pool.clone());
    let client_store = SqlOAuthClientStore::new(pool.clone());
    client_store
        .insert(&active_client("sql-cid"))
        .await
        .expect("insert oauth client");

    let jti = format!("atomic-jti-{}", uuid::Uuid::new_v4());
    assert!(
        store.try_mark_refresh_jti(&jti, 3600).await.unwrap(),
        "first atomic claim must succeed"
    );
    assert!(
        !store.try_mark_refresh_jti(&jti, 3600).await.unwrap(),
        "second atomic claim must return false (replay)"
    );

    let mut state = common::build_state_with_stores(
        pool,
        vec![],
        vec![],
        Arc::new(store),
        Arc::new(client_store),
    );
    state.user_service_url =
        spawn_mock_iam(json!({"tid": 5, "roles": ["user"], "permissions": []})).await;
    let app = build_router(state);
    let issuer = TokenIssuer::new(TEST_PRIVATE_PEM, "test-issuer").unwrap();
    let (rt, _) = issuer
        .issue_refresh_token("u-1", 5, Some("auth_code"), 3600)
        .unwrap();

    let (s1, s2) = tokio::join!(
        post_refresh(&app, "sql-cid", &rt),
        post_refresh(&app, "sql-cid", &rt)
    );
    let ok_count = [s1, s2].iter().filter(|&&s| s == StatusCode::OK).count();
    let unauth_count = [s1, s2]
        .iter()
        .filter(|&&s| s == StatusCode::UNAUTHORIZED)
        .count();
    assert_eq!(ok_count, 1, "SQL atomic replay: exactly 1 winner");
    assert_eq!(unauth_count, 1, "SQL atomic replay: duplicate rejected 401");
}

#[tokio::test]
async fn mysql_atomic_refresh_replay_protection() {
    let pool = common::spawn_mysql().await;
    run_sql_atomic_replay_suite(pool).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_atomic_refresh_replay_protection() {
    let url = match std::env::var("TEST_PG_URL") {
        Ok(u) if !u.trim().is_empty() => u,
        _ => {
            eprintln!("[fix_c_pg] TEST_PG_URL not set — skipped");
            return;
        }
    };
    let db_name = format!(
        "test_token_fixc_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let admin = sqlx::PgPool::connect(&url).await.expect("connect pg admin");
    sqlx::query(&format!("CREATE DATABASE \"{db_name}\""))
        .execute(&admin)
        .await
        .expect("create pg db");
    admin.close().await;

    let (base, _) = url.rsplit_once('/').expect("TEST_PG_URL /db");
    let test_url = format!("{base}/{db_name}");
    let pool = idevance_common_db::init_pool_with(&test_url, 5)
        .await
        .expect("connect pg db");
    token_service::db::ensure_schema(&pool)
        .await
        .expect("ensure token schema on pg");

    run_sql_atomic_replay_suite(pool).await;
}
