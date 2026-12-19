use idevance_common_jwt::{
    verify_token, JWKSCache, ServiceJwtCache, ServiceJwtConfig, ServiceJwtError,
};
use std::sync::Arc;
use std::time::Duration;

const TEST_PRIVATE_PEM: &str = include_str!("fixtures/test_private.pem");
const TEST_PUBLIC_PEM: &str = include_str!("fixtures/test_public.pem");

fn jwks() -> JWKSCache {
    JWKSCache::from_pem(TEST_PUBLIC_PEM).unwrap()
}

fn cache() -> ServiceJwtCache {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    ServiceJwtCache::new(
        ServiceJwtConfig {
            token_service_url: "http://localhost:9999".into(),
            bootstrap_token: "bt-test".into(),
            caller_service_name: "test-svc".into(),
            caller_tenant: 1,
            refresh_skew: Duration::from_secs(60),
            request_timeout: Duration::from_secs(5),
        },
        http,
        TEST_PRIVATE_PEM.to_string(),
    )
}

#[tokio::test]
async fn sign_local_roundtrip_works_for_service_jwt() {
    // Use the local-sign path (production is HTTP; tests use local for speed).
    let c = cache();
    let jwt = c
        .sign_local("iam-service", Duration::from_secs(120))
        .unwrap();
    // Verify using idevance_common_jwt (with the matching public key).
    let jwks = jwks();
    let verified = verify_token(&jwt, &jwks, Some("iam-service"))
        .await
        .unwrap();
    assert_eq!(verified["aud"], "iam-service");
    assert_eq!(verified["sub"], "test-svc");
    assert_eq!(verified["roles"][0], "service");
}

#[tokio::test]
async fn get_calls_http_when_cache_empty() {
    // Use a ServiceJwtCache whose http client will hit an unreachable URL.
    // We expect TokenServiceUnavailable error from the post, not a panic.
    let c = cache();
    let err = c.get("iam-service").await.unwrap_err();
    assert!(matches!(err, ServiceJwtError::TokenServiceUnavailable(_)));
}

#[tokio::test]
async fn refresh_failure_propagates() {
    let c = cache();
    let err = c.refresh("iam-service").await.unwrap_err();
    assert!(err.to_string().contains("token-service") || err.to_string().contains("connection"));
}

/// 2026-11-07 multi-tenant mint: per-tenant tokens must mint via HTTP per
/// (target, tid, ct) and never satisfy each other from the cache.
#[tokio::test]
async fn get_for_tenant_isolates_cache_keys() {
    let c = cache();

    // Different (tid, ct) combos each hit the (unreachable) token-service —
    // proving no cross-key cache reuse and that a per-tenant call never
    // resolves via the legacy fixed-tenant entry.
    let c2 = std::sync::Arc::new(c);
    let c3 = c2.clone();
    let (a, b, d) = tokio::join!(
        c2.get_for_tenant("file-service", 7, false),
        c3.get_for_tenant("file-service", 8, false),
        c2.get_for_tenant("file-service", 7, true),
    );
    assert!(a.is_err() && b.is_err() && d.is_err());

    // primed legacy entry must not satisfy per-tenant lookups either
    let c = cache();
    c.prime_cache("file-service", Duration::from_secs(300))
        .await
        .unwrap();
    let got = c.get("file-service").await; // legacy key resolves from cache (no HTTP)
    assert!(got.is_ok());
    let err = c
        .get_for_tenant("file-service", 7, false)
        .await
        .unwrap_err();
    assert!(matches!(err, ServiceJwtError::TokenServiceUnavailable(_)));
}

/// Regression (2026-11-07, caught by pm-api integration): the FIRST mint for
/// a (target,tid) must POST aud=<target>/tid=<tid> — the params lookup used
/// to fall back to the composite cache key as the audience with the config
/// tenant, producing aud="file-service:7", tid=1.
#[tokio::test]
async fn get_for_tenant_mints_explicit_aud_and_tid() {
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .and(header("authorization", "Bearer bt-test"))
        .and(body_partial_json(
            serde_json::json!({"aud": "file-service", "tid": 7}),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"access_token": "svc-jwt-1", "expires_in": 3600}),
            ),
        )
        .expect(1)
        .mount(&server)
        .await;

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let c = ServiceJwtCache::new(
        ServiceJwtConfig {
            token_service_url: server.uri(),
            bootstrap_token: "bt-test".into(),
            caller_service_name: "test-svc".into(),
            caller_tenant: 1,
            refresh_skew: Duration::from_secs(60),
            request_timeout: Duration::from_secs(5),
        },
        http,
        TEST_PRIVATE_PEM.to_string(),
    );
    let tok = c.get_for_tenant("file-service", 7, false).await.unwrap();
    assert_eq!(tok, "svc-jwt-1");
    // Second call must resolve from cache without another mint.
    let tok2 = c.get_for_tenant("file-service", 7, false).await.unwrap();
    assert_eq!(tok2, "svc-jwt-1");
    server.verify().await;
}

// ---------------------------------------------------------------------------
// SJA-01 singleflight tests (2026-12-17)
//
// All tests use wiremock as a controllable mock HTTP server; no real
// token-service is involved. `received_requests()` gives the exact POST
// count so tests can assert how many mints actually happened. Timeouts
// around awaits turn a potential deadlock regression into a test failure
// instead of a hung test run.
//
// Final acceptance round (2026-12-17): the FAILURE-path tests (shared
// failed mint, per-variant classification sharing, leader cancellation)
// moved into the crate (`src/service_jwt.rs`, `#[cfg(test)] mod tests`) so
// they can await waiter registration deterministically through the
// `#[cfg(test)]`-only hooks instead of the previous 500 ms delay window.
// The success-path tests below keep wiremock and are unchanged.
// ---------------------------------------------------------------------------

/// Cache wired to a wiremock server with the standard test identity.
fn concurrent_cache(uri: String) -> std::sync::Arc<ServiceJwtCache> {
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    std::sync::Arc::new(ServiceJwtCache::new(
        ServiceJwtConfig {
            token_service_url: uri,
            bootstrap_token: "bt-test".into(),
            caller_service_name: "test-svc".into(),
            caller_tenant: 1,
            refresh_skew: Duration::from_secs(60),
            request_timeout: Duration::from_secs(5),
        },
        http,
        TEST_PRIVATE_PEM.to_string(),
    ))
}

/// Number of mint POSTs the server actually received.
async fn mint_request_count(server: &wiremock::MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|req| req.url.path() == "/tokens/service-jwt")
        .count()
}

/// SJA-01 Test 1: cold-start stampede — 100 concurrent `get()` calls on the
/// same cache key must share ONE mint and all receive the identical JWT.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn singleflight_concurrent_cold_start_mints_once() {
    use tokio::sync::Barrier;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const CALLERS: usize = 100;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({
                    "access_token": "svc-jwt-cold",
                    "expires_in": 3600
                }))
                // Give the single leader mint time to run so every other
                // caller piles up as a waiter instead of a post-success hit.
                .set_delay(Duration::from_millis(200)),
        )
        .mount(&server)
        .await;

    let cache = concurrent_cache(server.uri());
    let barrier = Arc::new(Barrier::new(CALLERS + 1));
    let mut handles = Vec::with_capacity(CALLERS);
    for _ in 0..CALLERS {
        let cache = cache.clone();
        let barrier = barrier.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            cache.get("iam-service").await
        }));
    }
    // Release all callers at once.
    barrier.wait().await;

    let mut tokens = Vec::with_capacity(CALLERS);
    for h in handles {
        let tok = tokio::time::timeout(Duration::from_secs(10), h)
            .await
            .expect("no deadlock: get() must finish within 10s")
            .expect("caller task must not panic")
            .expect("cold-start mint must succeed");
        tokens.push(tok);
    }
    assert!(tokens.iter().all(|t| t == "svc-jwt-cold"));
    assert_eq!(
        mint_request_count(&server).await,
        1,
        "100 concurrent cold-start callers must collapse into exactly 1 mint"
    );
}

/// SJA-01 Test 2: two different audiences mint SEPARATELY (never share a
/// token) and are NOT serialized by any global lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn singleflight_different_audiences_mint_in_parallel() {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .and(body_partial_json(serde_json::json!({"aud": "svc-a"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"access_token": "jwt-a", "expires_in": 3600}))
                .set_delay(Duration::from_millis(500)),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .and(body_partial_json(serde_json::json!({"aud": "svc-b"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"access_token": "jwt-b", "expires_in": 3600}))
                .set_delay(Duration::from_millis(500)),
        )
        .mount(&server)
        .await;

    let cache = concurrent_cache(server.uri());
    let ca = cache.clone();
    let cb = cache.clone();
    let started = std::time::Instant::now();
    let (a, b) = tokio::join!(ca.get("svc-a"), cb.get("svc-b"));
    let elapsed = started.elapsed();

    assert_eq!(a.unwrap(), "jwt-a", "audience svc-a must get its own token");
    assert_eq!(b.unwrap(), "jwt-b", "audience svc-b must get its own token");
    assert_eq!(mint_request_count(&server).await, 2);
    // Coarse anti-serialization check: each mint is delayed 500ms, so a
    // global lock would make the pair take >= 1s. Generous slack for slow
    // machines, but strictly below the serial time.
    assert!(
        elapsed < Duration::from_millis(900),
        "different-audience mints must run in parallel, not serially (took {:?})",
        elapsed
    );
}

/// SJA-01 Test 3: different tenants mint separately, cache entries stay
/// isolated, and no caller ever receives another tenant's JWT.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn singleflight_different_tenants_are_isolated() {
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    for (tid, ct, token) in [
        (7, false, "jwt-t7"),
        (8, false, "jwt-t8"),
        (7, true, "jwt-t7-ct"),
    ] {
        // Exact body match: a ct=true request also contains {aud, tid}, so a
        // partial matcher would let the ct request satisfy the non-ct mock.
        let mut exact = serde_json::json!({"aud": "file-service", "tid": tid});
        if ct {
            exact["ct"] = serde_json::json!(true);
        }
        Mock::given(method("POST"))
            .and(path("/tokens/service-jwt"))
            .and(body_json(exact))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
                {"access_token": token, "expires_in": 3600}
            )))
            .mount(&server)
            .await;
    }

    let cache = concurrent_cache(server.uri());
    let (a, b, c) = tokio::join!(
        cache.get_for_tenant("file-service", 7, false),
        cache.get_for_tenant("file-service", 8, false),
        cache.get_for_tenant("file-service", 7, true),
    );
    assert_eq!(a.unwrap(), "jwt-t7");
    assert_eq!(b.unwrap(), "jwt-t8");
    assert_eq!(c.unwrap(), "jwt-t7-ct");
    assert_eq!(mint_request_count(&server).await, 3);

    // Repeat calls resolve from their own cache entry only — no extra mint,
    // no cross-tenant leakage.
    assert_eq!(
        cache
            .get_for_tenant("file-service", 7, false)
            .await
            .unwrap(),
        "jwt-t7"
    );
    assert_eq!(
        cache
            .get_for_tenant("file-service", 8, false)
            .await
            .unwrap(),
        "jwt-t8"
    );
    assert_eq!(
        cache.get_for_tenant("file-service", 7, true).await.unwrap(),
        "jwt-t7-ct"
    );
    assert_eq!(mint_request_count(&server).await, 3);
}

/// SJA-01 Test 5a: cancelling WAITING requests must not disturb the leader,
/// the remaining waiters, or cache consistency.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn singleflight_waiter_cancellation_is_safe() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"access_token": "jwt-live", "expires_in": 3600}))
                .set_delay(Duration::from_millis(300)),
        )
        .mount(&server)
        .await;

    let cache = concurrent_cache(server.uri());
    let leader_cache = cache.clone();
    let leader = tokio::spawn(async move { leader_cache.get("iam-service").await });
    // Let the leader register its in-flight entry first.
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut waiters = Vec::new();
    for _ in 0..5 {
        let cache = cache.clone();
        waiters.push(tokio::spawn(async move { cache.get("iam-service").await }));
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Cancel three of the five waiters mid-flight.
    for h in waiters.drain(..3) {
        h.abort();
    }

    // Leader and surviving waiters share the one mint result.
    let tok = tokio::time::timeout(Duration::from_secs(10), leader)
        .await
        .expect("no deadlock after waiter cancellation")
        .expect("leader task must not panic")
        .expect("leader mint must succeed");
    assert_eq!(tok, "jwt-live");
    for h in waiters {
        let tok = tokio::time::timeout(Duration::from_secs(10), h)
            .await
            .expect("no deadlock after waiter cancellation")
            .expect("surviving waiter task must not panic")
            .expect("surviving waiter must share the mint");
        assert_eq!(tok, "jwt-live");
    }
    assert_eq!(mint_request_count(&server).await, 1);

    // Cache stays consistent: a fresh caller hits the cache, no new mint.
    assert_eq!(cache.get("iam-service").await.unwrap(), "jwt-live");
    assert_eq!(mint_request_count(&server).await, 1);
}

/// SJA-01 Test 6: after one mint, all subsequent (even concurrent) callers
/// hit the cache — zero additional mint requests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn singleflight_cache_hit_after_first_mint() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const CALLERS: usize = 50;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
            {"access_token": "jwt-warm", "expires_in": 3600}
        )))
        .mount(&server)
        .await;

    let cache = concurrent_cache(server.uri());
    let first = cache.get("iam-service").await.unwrap();
    assert_eq!(first, "jwt-warm");

    let mut handles = Vec::with_capacity(CALLERS);
    for _ in 0..CALLERS {
        let cache = cache.clone();
        handles.push(tokio::spawn(async move { cache.get("iam-service").await }));
    }
    for h in handles {
        let tok = tokio::time::timeout(Duration::from_secs(10), h)
            .await
            .expect("no deadlock: cache hits must be instant")
            .expect("caller task must not panic")
            .expect("warm cache must serve");
        assert_eq!(tok, "jwt-warm");
    }
    assert_eq!(
        mint_request_count(&server).await,
        1,
        "cache hits must not trigger any additional mint"
    );
}

// ---------------------------------------------------------------------------
// SJA-03 one-time 401 recovery tests (2026-12-18)
//
// `recover_after_unauthorized` = conditional invalidation of the exact
// rejected token, then the normal `get()` path (SJA-01 singleflight).
// Same infra as the SJA-01 tests: wiremock origins, `prime_cache` for
// deterministic cached tokens, `received_requests()` as the mint counter,
// timeouts so a deadlock regression fails instead of hanging.
// ---------------------------------------------------------------------------

/// SJA-03 C-01: the cached token still equals the rejected one → the entry
/// is invalidated and exactly ONE recovery mint returns the new token; the
/// cache then serves it without further mints.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recover_invalidates_matching_token_and_mints_once() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
            {"access_token": "jwt-recovered", "expires_in": 3600}
        )))
        .mount(&server)
        .await;

    let cache = concurrent_cache(server.uri());
    let rejected = cache
        .prime_cache("iam-service", Duration::from_secs(300))
        .await
        .unwrap();

    let recovered = tokio::time::timeout(
        Duration::from_secs(10),
        cache.recover_after_unauthorized("iam-service", &rejected),
    )
    .await
    .expect("no deadlock: recovery must finish")
    .expect("recovery must mint the replacement token");
    assert_eq!(recovered, "jwt-recovered");

    // Exactly one mint happened, and the cache now serves it.
    assert_eq!(
        mint_request_count(&server).await,
        1,
        "recovery must perform exactly one mint"
    );
    assert_eq!(cache.get("iam-service").await.unwrap(), "jwt-recovered");
    assert_eq!(mint_request_count(&server).await, 1);
}

/// SJA-03 C-03: two concurrent recoveries carrying the SAME rejected token
/// must share ONE recovery mint through the SJA-01 singleflight and all
/// receive the identical new token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recover_concurrent_callers_share_one_recovery_mint() {
    use tokio::sync::Barrier;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const CALLERS: usize = 8;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!(
                    {"access_token": "jwt-recovered", "expires_in": 3600}
                ))
                .set_delay(Duration::from_millis(200)),
        )
        .mount(&server)
        .await;

    let cache = concurrent_cache(server.uri());
    let rejected = cache
        .prime_cache("iam-service", Duration::from_secs(300))
        .await
        .unwrap();

    let barrier = Arc::new(Barrier::new(CALLERS + 1));
    let mut handles = Vec::with_capacity(CALLERS);
    for _ in 0..CALLERS {
        let cache = cache.clone();
        let barrier = barrier.clone();
        let rejected = rejected.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            cache
                .recover_after_unauthorized("iam-service", &rejected)
                .await
        }));
    }
    barrier.wait().await;

    for h in handles {
        let tok = tokio::time::timeout(Duration::from_secs(10), h)
            .await
            .expect("no deadlock: recovery must finish")
            .expect("caller task must not panic")
            .expect("every recovery caller must share the mint");
        assert_eq!(tok, "jwt-recovered");
    }
    assert_eq!(
        mint_request_count(&server).await,
        1,
        "concurrent same-key recoveries must collapse into ONE mint"
    );
}

/// SJA-03 C-04: recovery invalidates ONLY its own target — the other
/// target's cache entry stays intact and serves without any mint.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recover_only_invalidates_its_own_target() {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .and(body_partial_json(serde_json::json!({"aud": "svc-a"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
            {"access_token": "jwt-a-new", "expires_in": 3600}
        )))
        .mount(&server)
        .await;

    let cache = concurrent_cache(server.uri());
    let t_a = cache
        .prime_cache("svc-a", Duration::from_secs(300))
        .await
        .unwrap();
    let t_b = cache
        .prime_cache("svc-b", Duration::from_secs(300))
        .await
        .unwrap();

    let recovered = cache
        .recover_after_unauthorized("svc-a", &t_a)
        .await
        .unwrap();
    assert_eq!(recovered, "jwt-a-new");
    assert_eq!(
        mint_request_count(&server).await,
        1,
        "only the recovered target may mint"
    );

    // svc-b was untouched by the svc-a recovery: cache hit, no mint.
    assert_eq!(cache.get("svc-b").await.unwrap(), t_b);
    assert_eq!(mint_request_count(&server).await, 1);
    // svc-a now serves its new token.
    assert_eq!(cache.get("svc-a").await.unwrap(), "jwt-a-new");
    assert_eq!(mint_request_count(&server).await, 1);
}

/// SJA-03 C-08 (cache level): when the recovery mint fails (origin 500), the
/// error propagates; the failed flight is cleaned up by the existing SJA-01
/// machinery, so a subsequent recovery mints successfully.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recover_propagates_mint_failure_and_stays_retryable() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    // First POST → 500, all later POSTs → success: wiremock's synchronous
    // Respond cannot branch on request count, so scope the 500 mock with
    // expect(1) and mount the success mock after it.
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
            {"access_token": "jwt-recovered", "expires_in": 3600}
        )))
        .mount(&server)
        .await;

    let cache = concurrent_cache(server.uri());
    let rejected = cache
        .prime_cache("iam-service", Duration::from_secs(300))
        .await
        .unwrap();

    let err = tokio::time::timeout(
        Duration::from_secs(10),
        cache.recover_after_unauthorized("iam-service", &rejected),
    )
    .await
    .expect("no deadlock: failed recovery must finish")
    .expect_err("recovery mint failure must propagate");
    assert!(
        matches!(err, ServiceJwtError::TokenServiceUnavailable(_)),
        "the mint failure classification must reach the recovery caller, got: {err}"
    );

    // The cache entry was invalidated before the mint attempt, so the retry
    // goes through a fresh mint and succeeds (SJA-01 failed-flight cleanup).
    let recovered = tokio::time::timeout(
        Duration::from_secs(10),
        cache.recover_after_unauthorized("iam-service", &rejected),
    )
    .await
    .expect("no deadlock: retry recovery must finish")
    .expect("retry recovery must succeed after the failed flight was cleaned up");
    assert_eq!(recovered, "jwt-recovered");
}

/// SJA-03: a recovery for a target that has NO cache entry performs no
/// conditional invalidation and simply falls through to the normal
/// `get()` mint path.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recover_with_unknown_target_mints_fresh() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
            {"access_token": "jwt-fresh", "expires_in": 3600}
        )))
        .mount(&server)
        .await;

    let cache = concurrent_cache(server.uri());
    let tok = cache
        .recover_after_unauthorized("unminted-target", "jwt-never-cached")
        .await
        .unwrap();
    assert_eq!(tok, "jwt-fresh");
    assert_eq!(mint_request_count(&server).await, 1);
}
