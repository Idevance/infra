//! SJA-03 (DEV-TASK-070 Phase C, OD-3): server-side proof that an exact 401
//! on the two audited POST endpoints originates from the auth middleware
//! BEFORE the handler executes — the precondition that makes the one-time
//! POST replay safe.
//!
//! The routers below replicate the PRODUCTION layer order in
//! `services/token-service/src/main.rs` (pinned at `main@879a267c`):
//!
//! ```text
//! Router::new().route(...).route_layer(caller_allowlist).layer(verify_aud)
//! ```
//!
//! In axum the LAST layer added is the OUTERMOST, so requests run
//! `verify_aud_principal_middleware` → caller allowlist → handler. The
//! handlers here are counting stand-ins (real handlers are source-verified
//! to return only 200/500, never 401); each counter is asserted by exactly
//! ONE test function, so the tests stay parallel-safe.
//!
//! Pure/in-memory: `build_state_inmemory` (allowlists contain `iam-service`,
//! JWKS = fixture public key); no DB, no network.

mod common;

use axum::{
    body::Body,
    extract::{Json, State},
    http::{header, Method, Request, StatusCode},
};
use idevance_common_jwt::sign_token;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tower::ServiceExt;

const TEST_PRIVATE_PEM: &str = common::TEST_PRIVATE_PEM;

/// Handler-execution counter for the `/tokens/user-jwt` stand-in. Used ONLY
/// by `post_401_never_executes_handler_valid_caller_executes_once`.
static USER_JWT_HANDLER_HITS: AtomicUsize = AtomicUsize::new(0);

/// Handler-execution counter for the `/internal/bootstrap/*` stand-ins. Used
/// ONLY by `bootstrap_401_never_executes_handler_valid_caller_executes_once`.
static BOOTSTRAP_HANDLER_HITS: AtomicUsize = AtomicUsize::new(0);

async fn counting_user_jwt_handler(
    State(_state): State<token_service::TokenServerState>,
    Json(_body): Json<serde_json::Value>,
) -> (StatusCode, &'static str) {
    USER_JWT_HANDLER_HITS.fetch_add(1, Ordering::SeqCst);
    (StatusCode::OK, "counting-handler-ok")
}

async fn counting_readiness_handler(
    State(_state): State<token_service::TokenServerState>,
) -> Json<serde_json::Value> {
    BOOTSTRAP_HANDLER_HITS.fetch_add(1, Ordering::SeqCst);
    Json(json!({"identities": [], "grants": []}))
}

async fn counting_ensure_grants_handler(
    State(_state): State<token_service::TokenServerState>,
    Json(_body): Json<serde_json::Value>,
) -> Json<serde_json::Value> {
    BOOTSTRAP_HANDLER_HITS.fetch_add(1, Ordering::SeqCst);
    Json(json!({"ensured": [], "conflicts": []}))
}

/// Production-shaped user-jwt router (mirrors main.rs exactly).
fn user_jwt_app(state: token_service::TokenServerState) -> axum::Router {
    axum::Router::new()
        .route(
            "/tokens/user-jwt",
            axum::routing::post(counting_user_jwt_handler),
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
        .with_state(state.clone())
}

/// Production-shaped internal-bootstrap router (mirrors main.rs exactly).
fn bootstrap_app(state: token_service::TokenServerState) -> axum::Router {
    axum::Router::new()
        .route(
            "/internal/bootstrap/readiness",
            axum::routing::get(counting_readiness_handler),
        )
        .route(
            "/internal/bootstrap/ensure-grants",
            axum::routing::post(counting_ensure_grants_handler),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            token_service::require_internal_bootstrap_caller_middleware,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            idevance_authz::verify_aud_principal_middleware::<token_service::TokenServerState>(
                "token-service",
            ),
        ))
        .with_state(state.clone())
}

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
    sign_token(TEST_PRIVATE_PEM, &claims, Duration::from_secs(3600)).expect("sign svc jwt")
}

async fn send(
    app: axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<&serde_json::Value>,
) -> StatusCode {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    if let Some(b) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        let resp = app
            .oneshot(builder.body(Body::from(b.to_string())).unwrap())
            .await
            .unwrap();
        return resp.status();
    }
    let resp = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    resp.status()
}

/// OD-3 / C-11 (server side): every middleware-rejected 401 (and the 403
/// allowlist denial) on `POST /tokens/user-jwt` executes the handler ZERO
/// times; only a request that passes both middlewares executes it exactly
/// once.
#[tokio::test]
async fn post_401_never_executes_handler_valid_caller_executes_once() {
    let state = common::build_state_inmemory();
    let app = user_jwt_app(state);

    USER_JWT_HANDLER_HITS.store(0, Ordering::SeqCst);

    // Missing Authorization header → 401, handler NOT executed.
    let status = send(
        app.clone(),
        Method::POST,
        "/tokens/user-jwt",
        None,
        Some(&json!({"user_id": "u-1"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "missing bearer must be 401"
    );
    assert_eq!(USER_JWT_HANDLER_HITS.load(Ordering::SeqCst), 0);

    // Invalid signature → 401, handler NOT executed.
    let bogus = "not-a-jwt";
    let status = send(
        app.clone(),
        Method::POST,
        "/tokens/user-jwt",
        Some(bogus),
        Some(&json!({"user_id": "u-1"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "invalid token must be 401"
    );
    assert_eq!(USER_JWT_HANDLER_HITS.load(Ordering::SeqCst), 0);

    // Valid signature, WRONG audience → 401, handler NOT executed.
    let wrong_aud = mint_service_jwt("iam-service", "file-service");
    let status = send(
        app.clone(),
        Method::POST,
        "/tokens/user-jwt",
        Some(&wrong_aud),
        Some(&json!({"user_id": "u-1"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "wrong audience must be 401"
    );
    assert_eq!(USER_JWT_HANDLER_HITS.load(Ordering::SeqCst), 0);

    // Valid aud=token-service but caller NOT in user_jwt_callers → 403 (not
    // 401): authorization denial, handler NOT executed, never a recovery
    // trigger for the client.
    let denied = mint_service_jwt("other-service", "token-service");
    let status = send(
        app.clone(),
        Method::POST,
        "/tokens/user-jwt",
        Some(&denied),
        Some(&json!({"user_id": "u-1"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "allowlist denial must be 403"
    );
    assert_eq!(USER_JWT_HANDLER_HITS.load(Ordering::SeqCst), 0);

    // Valid token + allowlisted caller → handler executes EXACTLY once (the
    // replay case: a recovered token lands here exactly once per request).
    let valid = mint_service_jwt("iam-service", "token-service");
    let status = send(
        app,
        Method::POST,
        "/tokens/user-jwt",
        Some(&valid),
        Some(&json!({"user_id": "u-1"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "middleware-passing request reaches the handler"
    );
    assert_eq!(
        USER_JWT_HANDLER_HITS.load(Ordering::SeqCst),
        1,
        "exactly one handler execution for the middleware-passing request"
    );
}

/// OD-3 / C-12 (server side): same proof for the internal-bootstrap pair —
/// 401 (readiness GET, ensure-grants POST) and 403 never execute the
/// handlers; the allowlisted caller executes exactly once per request.
#[tokio::test]
async fn bootstrap_401_never_executes_handler_valid_caller_executes_once() {
    let state = common::build_state_inmemory();
    let app = bootstrap_app(state);

    BOOTSTRAP_HANDLER_HITS.store(0, Ordering::SeqCst);

    // Readiness GET with an invalid token → 401, handler NOT executed.
    let status = send(
        app.clone(),
        Method::GET,
        "/internal/bootstrap/readiness",
        Some("not-a-jwt"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(BOOTSTRAP_HANDLER_HITS.load(Ordering::SeqCst), 0);

    // ensure-grants POST with a WRONG-audience token → 401, handler NOT
    // executed.
    let wrong_aud = mint_service_jwt("iam-service", "file-service");
    let status = send(
        app.clone(),
        Method::POST,
        "/internal/bootstrap/ensure-grants",
        Some(&wrong_aud),
        Some(&json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(BOOTSTRAP_HANDLER_HITS.load(Ordering::SeqCst), 0);

    // ensure-grants POST with a caller NOT in internal_bootstrap_callers →
    // 403, handler NOT executed.
    let denied = mint_service_jwt("notification-service", "token-service");
    let status = send(
        app.clone(),
        Method::POST,
        "/internal/bootstrap/ensure-grants",
        Some(&denied),
        Some(&json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(BOOTSTRAP_HANDLER_HITS.load(Ordering::SeqCst), 0);

    // Allowlisted caller, valid token → both handlers execute exactly once
    // (each endpoint's replay lands here at most once per request).
    let valid = mint_service_jwt("iam-service", "token-service");
    let status = send(
        app.clone(),
        Method::GET,
        "/internal/bootstrap/readiness",
        Some(&valid),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let status = send(
        app,
        Method::POST,
        "/internal/bootstrap/ensure-grants",
        Some(&valid),
        Some(&json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        BOOTSTRAP_HANDLER_HITS.load(Ordering::SeqCst),
        2,
        "readiness + ensure-grants: exactly one handler execution each"
    );
}
