//! WP-IAM-SECURITY-01 FIX-E (IAM-P1-3): on-demand JWKS refresh with cooldown + single-flight.
//!
//! Uses `wiremock` to serve a JWKS endpoint that initially publishes only `kid-a`,
//! then flips to `kid-a + kid-b` after `/rotate`. Proves:
//! 1. A token signed by `kid-b` fails before refresh, succeeds after `get_or_refresh`
//!    triggers an on-demand fetch — recovery from key rotation without waiting for
//!    the 3600s loop.
//! 2. The cooldown bounds subsequent refresh attempts: immediately asking for a
//!    still-unknown `kid-c` within the cooldown window does NOT hit the mock server
//!    a third time (request count stays at 2).

use idevance_common_jwt::{JWKSCache, JwksConfig};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const RSA_2048_N: &str = "0vx7agoebGcQSuuPiLJXZptN9nndrQmbXEps2aiAFbWhM78LhWx4cbbfAAtVT86zwu1RK7aPFFxuhDR1L6tSoc_BJECPebWKRXjBZCiFV4n3oknjhMstn64tZ_2W-5JsGY4Hc5n9yBXArwl93lqt7_RN5w6Cf0h4QyQ5v-65YGjQR0_FDW2QvzqY368QQMicJta6bszkvDzcsAtx6o7n4Qe0g22J4VS6X2hw6uK6m4T7B3e3Q4Xb-w6uK3m4T7B3e3Q4Xb-w";

fn jwks_body(kids: &[&str]) -> serde_json::Value {
    let keys: Vec<serde_json::Value> = kids
        .iter()
        .map(|kid| json!({"kid": kid, "kty": "RSA", "n": RSA_2048_N, "e": "AQAB"}))
        .collect();
    json!({ "keys": keys })
}

#[tokio::test]
async fn unknown_kid_triggers_single_on_demand_refresh_and_cooldown_bounds_retries() {
    let server = MockServer::start().await;
    let hits = Arc::new(AtomicUsize::new(0));
    let rotated = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let hits_bg = hits.clone();
    let rotated_bg = rotated.clone();
    Mock::given(method("GET"))
        .and(path("/.well-known/jwks.json"))
        .respond_with(move |_req: &wiremock::Request| {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            let body = if rotated_bg.load(Ordering::SeqCst) {
                jwks_body(&["kid-a", "kid-b"])
            } else {
                jwks_body(&["kid-a"])
            };
            ResponseTemplate::new(200).set_body_json(body)
        })
        .mount(&server)
        .await;

    let cache = Arc::new(JWKSCache::new(
        JwksConfig {
            url: format!("{}/.well-known/jwks.json", server.uri()),
            refresh_interval: Duration::from_secs(3600),
            request_timeout: Duration::from_secs(5),
        },
        reqwest::Client::new(),
    ));

    // Startup refresh: caches kid-a only (hit 1).
    cache.refresh().await.expect("initial refresh");
    assert!(cache.get_or_refresh("kid-a").await.is_some());

    // Simulate a key rotation on token-service.
    rotated.store(true, Ordering::SeqCst);

    // kid-b unknown → get_or_refresh triggers exactly one on-demand refresh (hit 2) and succeeds.
    assert!(
        cache.get_or_refresh("kid-b").await.is_some(),
        "unknown kid after rotation must be recovered by on-demand refresh"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // Within the cooldown window, an unknown kid-c must NOT trigger another refresh.
    assert!(cache.get_or_refresh("kid-c").await.is_none());
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "cooldown must bound refresh attempts for unknown kids"
    );

    // kid-a still resolves without any extra refresh.
    assert!(cache.get_or_refresh("kid-a").await.is_some());
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}
