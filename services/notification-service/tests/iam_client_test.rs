//! Smoke tests for the deprecated `IamMemberClient::by_role` / `by_dept` /
//! `expand_scopes` methods — kept alive during the Phase 5B-fu3 migration
//! for `CrossTenant` reads until local `ntf_user_projection` covers them.
#![allow(deprecated)]

use idevance_common_http::{ResilienceConfig, ResilientClient};
use idevance_common_jwt::{ServiceJwtCache, ServiceJwtConfig};
use notification_service::iam_client::IamMemberClient;
use std::sync::Arc;
use std::time::Duration;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TEST_PRIVATE_PEM: &str = include_str!("fixtures/test_private.pem");

async fn client(base_url: String) -> IamMemberClient {
    let http = Arc::new(ResilientClient::new(
        reqwest::Client::new(),
        ResilienceConfig::default(),
        Arc::new(idevance_common_http::NoopObserver),
    ));
    let service_jwt = Arc::new(ServiceJwtCache::new(
        ServiceJwtConfig {
            token_service_url: "http://localhost:0".into(),
            bootstrap_token: "test-bt".into(),
            caller_service_name: "notification-service".into(),
            caller_tenant: 1,
            refresh_skew: Duration::from_secs(60),
            request_timeout: Duration::from_secs(5),
        },
        reqwest::Client::new(),
        TEST_PRIVATE_PEM.to_string(),
    ));
    service_jwt
        .prime_cache("iam-service", Duration::from_secs(300))
        .await
        .unwrap();
    IamMemberClient::new(http, base_url, service_jwt)
}

#[tokio::test]
async fn by_role_passes_tenant_id_in_query() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/iam/internal/users/by-role/admin"))
        .and(query_param("tenant_id", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"items": ["u1", "u2"], "page": 1, "size": 1000, "total": 2, "truncated": false}),
        ))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(server.uri()).await;
    let result = c.by_role("admin", 2).await.unwrap();
    assert_eq!(result, vec!["u1", "u2"]);
}

#[tokio::test]
async fn by_dept_passes_tenant_id_in_query() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/iam/internal/users/by-dept/o1"))
        .and(query_param("tenant_id", "3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"items": ["u3"], "page": 1, "size": 1000, "total": 1, "truncated": false}),
        ))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(server.uri()).await;
    let result = c.by_dept("o1", 3).await.unwrap();
    assert_eq!(result, vec!["u3"]);
}

#[tokio::test]
async fn fetch_items_returns_error_on_500() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let c = client(server.uri()).await;
    let result = c.by_role("admin", 1).await;
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// SJA-03: one-time 401 recovery on the audited GET call paths
// (`fetch_membership_bootstrap` and the deprecated by-role/by-dept fallback).
//
// The service-jwt cache is primed with a locally-signed token (the "rejected"
// T1); a wiremock token-service stands in for the recovery mint (T2 =
// `jwt-recovered`). The IAM mock branches on the exact Authorization header,
// so every assertion pins the token that was actually sent. Request counts
// come from `received_requests()` — client send counts AND mint counts.
// ---------------------------------------------------------------------------

const BOOTSTRAP_PATH: &str = "/iam/internal/membership-bootstrap";

/// Client with a working mint path: the cache is primed with a locally
/// signed token (returned for exact-header mocking) and recovery mints hit
/// the wiremock `token_uri`.
async fn recovery_client(base_url: String, token_uri: String) -> (IamMemberClient, String) {
    let http = Arc::new(ResilientClient::new(
        reqwest::Client::new(),
        ResilienceConfig::default(),
        Arc::new(idevance_common_http::NoopObserver),
    ));
    let service_jwt = Arc::new(ServiceJwtCache::new(
        ServiceJwtConfig {
            token_service_url: token_uri,
            bootstrap_token: "test-bt".into(),
            caller_service_name: "notification-service".into(),
            caller_tenant: 1,
            refresh_skew: Duration::from_secs(60),
            request_timeout: Duration::from_secs(5),
        },
        reqwest::Client::new(),
        TEST_PRIVATE_PEM.to_string(),
    ));
    let primed = service_jwt
        .prime_cache("iam-service", Duration::from_secs(300))
        .await
        .unwrap();
    (IamMemberClient::new(http, base_url, service_jwt), primed)
}

/// Mock: the recovery mint on the token-service stand-in.
async fn mount_mint(server: &MockServer) {
    use wiremock::matchers::body_partial_json;
    Mock::given(method("POST"))
        .and(body_partial_json(serde_json::json!({"aud": "iam-service"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
            {"access_token": "jwt-recovered", "expires_in": 3600}
        )))
        .mount(server)
        .await;
}

/// GET count on `path` (how many attempts the client actually sent).
async fn get_count(server: &MockServer, path: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|req| req.method == "GET" && req.url.path() == path)
        .count()
}

/// Mint POST count on the token-service stand-in.
async fn mint_count(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|req| req.url.path() == "/tokens/service-jwt")
        .count()
}

/// C-10: first GET (primed T1) → 401; recovery mint (T2 = jwt-recovered);
/// replay GET (T2) → 200. Exactly two GETs with the pinned tokens, one mint.
#[tokio::test]
async fn membership_bootstrap_recovers_once_after_401() {
    use wiremock::matchers::header;
    let iam = MockServer::start().await;
    let token = MockServer::start().await;
    let (c, primed) = recovery_client(iam.uri(), token.uri()).await;

    mount_mint(&token).await;
    Mock::given(method("GET"))
        .and(path(BOOTSTRAP_PATH))
        .and(header("authorization", format!("Bearer {primed}")))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&iam)
        .await;
    Mock::given(method("GET"))
        .and(path(BOOTSTRAP_PATH))
        .and(header("authorization", "Bearer jwt-recovered"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tenant_id": 1,
            "mappings": {"u1": {"role_ids": ["r1"], "dept_id": null}}
        })))
        .expect(1)
        .mount(&iam)
        .await;

    let body = c
        .fetch_membership_bootstrap()
        .await
        .expect("recovery must succeed");
    assert_eq!(body.tenant_id, 1);
    assert_eq!(body.mappings.len(), 1);
    assert_eq!(get_count(&iam, BOOTSTRAP_PATH).await, 2);
    assert_eq!(mint_count(&token).await, 1);
}

/// C-09 (client side): the replayed request ALSO returns 401 → terminal.
/// Exactly two GETs and one recovery mint; the error is the original
/// non-success mapping, never a retry loop.
#[tokio::test]
async fn membership_bootstrap_second_401_is_terminal() {
    let iam = MockServer::start().await;
    let token = MockServer::start().await;
    let (c, _primed) = recovery_client(iam.uri(), token.uri()).await;

    mount_mint(&token).await;
    Mock::given(method("GET"))
        .and(path(BOOTSTRAP_PATH))
        .respond_with(ResponseTemplate::new(401))
        .mount(&iam)
        .await;

    let err = c
        .fetch_membership_bootstrap()
        .await
        .expect_err("second 401 must be terminal");
    assert!(
        format!("{err:?}").contains("status 401"),
        "the original status mapping must surface, got: {err:?}"
    );
    assert_eq!(get_count(&iam, BOOTSTRAP_PATH).await, 2);
    assert_eq!(mint_count(&token).await, 1);
}

/// C-07: 403 is authorization, not authentication — exactly one GET, no
/// recovery mint, original error mapping.
#[tokio::test]
async fn membership_bootstrap_403_never_recovers() {
    let iam = MockServer::start().await;
    let token = MockServer::start().await;
    let (c, _primed) = recovery_client(iam.uri(), token.uri()).await;

    Mock::given(method("GET"))
        .and(path(BOOTSTRAP_PATH))
        .respond_with(ResponseTemplate::new(403))
        .mount(&iam)
        .await;

    let err = c
        .fetch_membership_bootstrap()
        .await
        .expect_err("403 must fail without recovery");
    assert!(
        format!("{err:?}").contains("status 403"),
        "the original status mapping must surface, got: {err:?}"
    );
    assert_eq!(get_count(&iam, BOOTSTRAP_PATH).await, 1);
    assert_eq!(mint_count(&token).await, 0);
}

/// C-06: 500 keeps its existing semantics (and ResilientClient does not
/// retry it) — exactly one GET, no recovery.
#[tokio::test]
async fn membership_bootstrap_500_never_recovers() {
    let iam = MockServer::start().await;
    let token = MockServer::start().await;
    let (c, _primed) = recovery_client(iam.uri(), token.uri()).await;

    Mock::given(method("GET"))
        .and(path(BOOTSTRAP_PATH))
        .respond_with(ResponseTemplate::new(500))
        .mount(&iam)
        .await;

    let result = c.fetch_membership_bootstrap().await;
    assert!(result.is_err());
    assert_eq!(get_count(&iam, BOOTSTRAP_PATH).await, 1);
    assert_eq!(mint_count(&token).await, 0);
}

/// C-10 (legacy fallback path): `by_role` → `fetch_items` recovers exactly
/// once after a 401 and replays with the recovered token.
#[tokio::test]
async fn by_role_recovers_once_after_401() {
    use wiremock::matchers::header;
    let iam = MockServer::start().await;
    let token = MockServer::start().await;
    let (c, primed) = recovery_client(iam.uri(), token.uri()).await;

    mount_mint(&token).await;
    Mock::given(method("GET"))
        .and(path("/iam/internal/users/by-role/admin"))
        .and(header("authorization", format!("Bearer {primed}")))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&iam)
        .await;
    Mock::given(method("GET"))
        .and(path("/iam/internal/users/by-role/admin"))
        .and(header("authorization", "Bearer jwt-recovered"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": ["u1", "u2"], "page": 1, "size": 1000, "total": 2, "truncated": false
        })))
        .expect(1)
        .mount(&iam)
        .await;

    let items = c.by_role("admin", 1).await.expect("recovery must succeed");
    assert_eq!(items, vec!["u1", "u2"]);
    assert_eq!(
        get_count(&iam, "/iam/internal/users/by-role/admin").await,
        2
    );
    assert_eq!(mint_count(&token).await, 1);
}
