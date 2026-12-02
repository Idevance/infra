//! WP-RELEASE-FIX-2 (TEN-P0-2) prue_backend global menu authorization tests (PURE SQLite).
//!
//! Covers:
//! 1. Anonymous reads (`/get-async-routes`, `/pure/menu-configs`) rejected with 401.
//! 2. Single-tenant `tenant_admin` (even with `IAM_MENU_READ`) CANNOT create or mutate global menu -> 403.
//! 3. `service` JWT (even with `ct=true`) CANNOT read or mutate global menu -> 403.
//! 4. Low-privilege user without `IAM_MENU_READ` gets 403 on `/pure/menu-configs`, allowed on `/get-async-routes`.
//! 5. Trusted `platform_admin` (`tenant_id == 1 && ct == true`) can create & list menu configs -> 200.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use digua_common_jwt::{sign_token, JWKSCache};
use prue_backend::{db::ensure_schema, routes::routes, state::AppState};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const TEST_PRIVATE_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_private.pem");
const TEST_PUBLIC_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_public.pem");

fn sign_jwt(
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

async fn send(
    app: &axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<serde_json::Value>,
) -> StatusCode {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("Authorization", format!("Bearer {tok}"));
    }
    let req = if let Some(v) = body {
        builder
            .header("Content-Type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    app.clone().oneshot(req).await.unwrap().status()
}

#[tokio::test]
async fn global_menu_configs_enforce_platform_admin_write_and_authenticated_read() {
    let pool = digua_common_db::init_pool_with("sqlite::memory:", 1)
        .await
        .expect("init sqlite memory db");
    ensure_schema(&pool).await.expect("ensure prue schema");
    let jwks = Arc::new(JWKSCache::from_pem(TEST_PUBLIC_PEM).expect("jwks"));
    let app = routes(AppState::new(pool, jwks));

    // 1. Anonymous read -> 401
    assert_eq!(
        send(&app, Method::GET, "/get-async-routes", None, None).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&app, Method::GET, "/pure/menu-configs", None, None).await,
        StatusCode::UNAUTHORIZED
    );

    let draft_body = json!({
        "name": "Evil Tenant Override",
        "routes_json": []
    });

    // 2. Single-tenant tenant_admin (tenant 2) -> 403 on write, 200 on read with IAM_MENU_READ
    let tenant_admin_tok = sign_jwt(
        "t2-admin",
        2,
        false,
        &["tenant_admin"],
        &["IAM_MENU_READ", "IAM_MENU_CREATE"],
    );
    assert_eq!(
        send(
            &app,
            Method::POST,
            "/pure/menu-configs",
            Some(&tenant_admin_tok),
            Some(draft_body.clone())
        )
        .await,
        StatusCode::FORBIDDEN,
        "single-tenant tenant_admin must NOT overwrite global menu configs"
    );
    assert_eq!(
        send(
            &app,
            Method::GET,
            "/pure/menu-configs",
            Some(&tenant_admin_tok),
            None
        )
        .await,
        StatusCode::OK
    );

    // 3. Service JWT with ct=true -> 403 on both write and list
    let svc_tok = sign_jwt("file-service", 1, true, &["service"], &[]);
    assert_eq!(
        send(
            &app,
            Method::POST,
            "/pure/menu-configs",
            Some(&svc_tok),
            Some(draft_body.clone())
        )
        .await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(
            &app,
            Method::GET,
            "/pure/menu-configs",
            Some(&svc_tok),
            None
        )
        .await,
        StatusCode::FORBIDDEN
    );

    // 4. Low-privilege human user without IAM_MENU_READ -> 403 on /pure/menu-configs, 200 on /get-async-routes
    let user_tok = sign_jwt("normal-user", 2, false, &["user"], &[]);
    assert_eq!(
        send(
            &app,
            Method::GET,
            "/pure/menu-configs",
            Some(&user_tok),
            None
        )
        .await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(
            &app,
            Method::GET,
            "/get-async-routes",
            Some(&user_tok),
            None
        )
        .await,
        StatusCode::OK
    );

    // 5. Trusted platform_admin (tenant 1, ct=true) -> 200 on create & list
    let pa_tok = sign_jwt("root", 1, true, &["platform_admin"], &[]);
    assert_eq!(
        send(
            &app,
            Method::POST,
            "/pure/menu-configs",
            Some(&pa_tok),
            Some(draft_body)
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        send(&app, Method::GET, "/pure/menu-configs", Some(&pa_tok), None).await,
        StatusCode::OK
    );
}
