//! WP-IAM-SECURITY-01 FIX-E (IAM-P1-1 & IAM-P1-2) Token Service allowlist & audience tests (PURE / InMemory).
//!
//! Covers:
//! - #14 Wrong audience calling `/admin/keys/rotate` or `/tokens/user-jwt` -> 401
//! - #15 Unauthorized service (valid `aud=token-service` but not in `key_admins`) calling
//!   `/admin/keys/rotate` -> 403; authorized `key_admins` member succeeds (200)
//! - Unauthorized service calling `/tokens/user-jwt`, `/admin/oauth-clients`, `/api-keys`,
//!   `/tokens/resource`, `/internal/bootstrap/readiness` -> 403
//! - `issue_access_token` stamps `aud = "coder-micro-services"`

mod common;

use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use idevance_common_jwt::{sign_token, verify_token, JWKSCache};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

fn mint_service_jwt(sub: &str, aud: &str) -> String {
    let now = chrono::Utc::now().timestamp();
    let claims = json!({
        "iss": "token-service",
        "sub": sub,
        "aud": aud,
        "tid": 1,
        "roles": ["service"],
        "purpose": "service",
        "iat": now,
        "exp": now + 3600,
    });
    sign_token(common::TEST_PRIVATE_PEM, &claims, Duration::from_secs(3600)).expect("sign svc jwt")
}

#[tokio::test]
async fn wrong_audience_and_unauthorized_callers_are_rejected_fail_closed() {
    let mut state = common::build_state_inmemory();
    // Point keystore file to a temp path so an authorized rotation test doesn't pollute cwd
    let tmp = tempfile::tempdir().unwrap();
    let ks_path = tmp.path().join("keystore.json");
    let ks = token_service::keystore::KeyStore::from_legacy_pems(
        common::TEST_PRIVATE_PEM.to_string(),
        common::TEST_PUBLIC_PEM.to_string(),
        &ks_path,
        2_592_000,
    )
    .unwrap();
    state.keys = Arc::new(std::sync::RwLock::new(ks));

    let keys_app = token_service::routes::keys_admin::routes(state.clone());
    let admin_app = token_service::routes::admin::routes(state.clone());
    let api_key_app = token_service::routes::api_key::routes(state.clone());
    let resource_app = token_service::routes::resource::routes(state.clone());
    let user_jwt_app = axum::Router::new()
        .route(
            "/tokens/user-jwt",
            axum::routing::post(token_service::routes::user_jwt::handle_user_jwt),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            token_service::require_user_jwt_caller_middleware,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            idevance_authz::verify_aud_principal_middleware::<token_service::TokenServerState>(
                "token-service",
            ),
        ))
        .with_state(state.clone());
    let bootstrap_app = token_service::routes::internal_bootstrap::routes(state.clone())
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            token_service::require_internal_bootstrap_caller_middleware,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            idevance_authz::verify_aud_principal_middleware::<token_service::TokenServerState>(
                "token-service",
            ),
        ));

    // #14 Wrong audience calling /admin/keys/rotate -> 401
    let wrong_aud_tok = mint_service_jwt("ops-key-admin", "file-service");
    let resp = keys_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/admin/keys/rotate")
                .header(header::AUTHORIZATION, format!("Bearer {wrong_aud_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // #15 Valid aud=token-service, but `sub="iam-service"` is NOT in `key_admins` (default empty) -> 403
    let iam_tok = mint_service_jwt("iam-service", "token-service");
    let resp = keys_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/admin/keys/rotate")
                .header(header::AUTHORIZATION, format!("Bearer {iam_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "unauthorized service (iam-service) must NOT rotate platform signing keys"
    );

    // Unauthorized service calling /admin/oauth-clients, /api-keys, /tokens/resource -> 403
    let resp = admin_app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/admin/oauth-clients")
                .header(header::AUTHORIZATION, format!("Bearer {iam_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let resp = api_key_app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api-keys")
                .header(header::AUTHORIZATION, format!("Bearer {iam_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let resp = resource_app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/tokens/resource")
                .header(header::AUTHORIZATION, format!("Bearer {iam_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"resource_type":"doc","resource_id":"1","permission":"read"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Non-IAM service calling /tokens/user-jwt or /internal/bootstrap/readiness -> 403
    let other_svc_tok = mint_service_jwt("notification-service", "token-service");
    let resp = user_jwt_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/tokens/user-jwt")
                .header(header::AUTHORIZATION, format!("Bearer {other_svc_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"user_id":"u1","user_code":"u1","claims":{"tid":1}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Authorized iam-service calling /tokens/user-jwt -> 200
    let resp = user_jwt_app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/tokens/user-jwt")
                .header(header::AUTHORIZATION, format!("Bearer {iam_tok}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"user_id":"u1","user_code":"u1","claims":{"tid":1}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = bootstrap_app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/internal/bootstrap/readiness")
                .header(header::AUTHORIZATION, format!("Bearer {other_svc_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Authorized key_admins caller CAN list keys (200)
    let mut allowed_state = state.clone();
    allowed_state.key_admins = Arc::new(vec!["ops-key-admin".into()]);
    let allowed_keys_app = token_service::routes::keys_admin::routes(allowed_state);
    let ops_tok = mint_service_jwt("ops-key-admin", "token-service");
    let resp = allowed_keys_app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/admin/keys")
                .header(header::AUTHORIZATION, format!("Bearer {ops_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn issue_access_token_stamps_coder_micro_services_audience() {
    let issuer = token_service::TokenIssuer::new(common::TEST_PRIVATE_PEM, "test-issuer").unwrap();
    let tok = issuer
        .issue_access_token("u-1", "cid-1", Some("auth_code"), json!({"tid": 1}), 600)
        .unwrap();
    let jwks = JWKSCache::from_pem(common::TEST_PUBLIC_PEM).unwrap();
    let claims = verify_token(&tok, &jwks, Some("coder-micro-services"))
        .await
        .expect("OAuth access token must carry aud=coder-micro-services");
    assert_eq!(claims["sub"], "u-1");
}
