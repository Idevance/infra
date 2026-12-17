use digua_common_jwt::{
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
    // Verify using digua_common_jwt (with the matching public key).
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

/// SJA-01 Test 4: the first mint FAILS — concurrent waiters share the
/// failure without deadlocking, and a NEW request afterwards can mint
/// successfully and prime the cache again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn singleflight_failed_mint_is_shared_then_retryable() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    // Exactly one failing mint (up_to_n_times guards against a singleflight
    // regression leaking the failure to fresh callers), then success.
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_string("boom")
                .set_delay(Duration::from_millis(100)),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
            {"access_token": "jwt-retry", "expires_in": 3600}
        )))
        .mount(&server)
        .await;

    let cache = concurrent_cache(server.uri());
    let mut handles = Vec::new();
    for _ in 0..8 {
        let cache = cache.clone();
        handles.push(tokio::spawn(async move { cache.get("iam-service").await }));
    }
    let mut ok = 0;
    let mut err = 0;
    for h in handles {
        let res = tokio::time::timeout(Duration::from_secs(10), h)
            .await
            .expect("no deadlock: failed mint must not block waiters")
            .expect("caller task must not panic");
        match res {
            Ok(_) => ok += 1,
            Err(_) => err += 1,
        }
    }
    assert_eq!(
        (ok, err),
        (0, 8),
        "all concurrent callers must share the failed mint"
    );
    assert_eq!(
        mint_request_count(&server).await,
        1,
        "a failed mint must still collapse concurrent callers into ONE attempt"
    );

    // The next new request retries the mint and succeeds; the cache then
    // serves normally with zero further mints.
    let tok = cache.get("iam-service").await.unwrap();
    assert_eq!(tok, "jwt-retry");
    assert_eq!(cache.get("iam-service").await.unwrap(), "jwt-retry");
    assert_eq!(mint_request_count(&server).await, 2);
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

/// SJA-01 Test 5b: cancelling the MINTING (leader) request must not leave a
/// permanent lock — the waiter fails fast instead of hanging, and a fresh
/// caller becomes a new leader and mints successfully.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn singleflight_leader_cancellation_leaves_no_permanent_lock() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"access_token": "jwt-final", "expires_in": 3600}))
                .set_delay(Duration::from_millis(400)),
        )
        .mount(&server)
        .await;

    let cache = concurrent_cache(server.uri());
    let leader_cache = cache.clone();
    let leader = tokio::spawn(async move { leader_cache.get("iam-service").await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let waiter_cache = cache.clone();
    let waiter = tokio::spawn(async move { waiter_cache.get("iam-service").await });
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Cancel the minting request while its HTTP call is in flight.
    leader.abort();

    // The waiter must observe the cancelled mint quickly — not hang forever.
    // A cancelled flight has no mint classification to share, so waiters get
    // the recoverable `Internal` classification (never a token, never a
    // misclassified mint failure).
    let started = std::time::Instant::now();
    let res = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("waiter deadlocked on a cancelled leader")
        .expect("waiter task must not panic")
        .expect_err("waiter of a cancelled leader must get an error, never a token");
    assert!(
        matches!(res, ServiceJwtError::Internal(_)),
        "waiter of a cancelled leader must get the recoverable Internal classification, got: {res}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "waiter must fail fast after the leader was cancelled (took {:?})",
        started.elapsed()
    );

    // No permanent lock: a fresh caller becomes a new leader and mints.
    let tok = tokio::time::timeout(Duration::from_secs(10), cache.get("iam-service"))
        .await
        .expect("no deadlock after cancelled leader")
        .expect("fresh mint after cancelled leader must succeed");
    assert_eq!(tok, "jwt-final");

    // Cache consistency afterwards: further callers hit the cache.
    assert_eq!(cache.get("iam-service").await.unwrap(), "jwt-final");
    assert_eq!(
        mint_request_count(&server).await,
        2,
        "exactly the cancelled attempt plus one fresh mint"
    );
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
// SJA-01 P2: Leader / Waiter error-classification consistency (2026-12-17)
//
// One shared mint must present the SAME error classification to the leader
// and every waiter. The failing response is delayed so all callers released
// by the barrier join the leader's flight while the mint is still running;
// the mint-count assertions then PROVE the intended shape rather than hoping
// for it: exactly one POST means exactly one leader, and with N callers all
// N-1 others must have been waiters sharing that flight (any caller that
// missed the flight would have re-minted — and hit the success mock, which
// the all-failed assertion rejects).
// ---------------------------------------------------------------------------

/// Run `CALLERS` concurrent cold `get()` calls against a token-service whose
/// FIRST mint fails with `failing` (delayed inside so the waiters join the
/// leader's flight) and whose later mints succeed. Asserts singleflight
/// collapse (exactly one mint) and post-failure recovery: the failed flight
/// is cleaned up, the next caller re-mints and succeeds, then the cache
/// serves without further mints. Returns every caller's error.
async fn concurrent_failed_mint_errors(
    failing: wiremock::ResponseTemplate,
) -> Vec<ServiceJwtError> {
    use tokio::sync::Barrier;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const CALLERS: usize = 8;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(failing.set_delay(Duration::from_millis(500)))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
            {"access_token": "jwt-retry", "expires_in": 3600}
        )))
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
    barrier.wait().await;

    let mut errors = Vec::with_capacity(CALLERS);
    for h in handles {
        let res = tokio::time::timeout(Duration::from_secs(10), h)
            .await
            .expect("no deadlock: failed mint must not block waiters")
            .expect("caller task must not panic");
        errors.push(res.expect_err("every caller must share the failed mint"));
    }
    assert_eq!(
        mint_request_count(&server).await,
        1,
        "one failed mint must collapse all callers into ONE attempt: \
         exactly one leader, all {CALLERS} - 1 others waiters on that flight"
    );

    // Failed flight must be cleaned up: the next caller becomes a fresh
    // leader and mints successfully; afterwards the cache serves normally.
    assert_eq!(cache.get("iam-service").await.unwrap(), "jwt-retry");
    assert_eq!(cache.get("iam-service").await.unwrap(), "jwt-retry");
    assert_eq!(mint_request_count(&server).await, 2);

    errors
}

/// Assert every caller observed the same classification and the exact same
/// diagnostics — classification consistency, not just `is_err()`.
fn assert_all_callers_share_classification(
    errors: &[ServiceJwtError],
    expected: fn(&ServiceJwtError) -> bool,
    expected_label: &str,
) {
    assert!(
        !errors.is_empty(),
        "test must have one leader and at least one waiter"
    );
    for e in errors {
        assert!(
            expected(e),
            "every caller (leader and waiters) must classify as {expected_label}, got: {e}"
        );
    }
    let first = errors[0].to_string();
    assert!(
        errors.iter().all(|e| e.to_string() == first),
        "waiters must carry the leader's exact diagnostics: {errors:?}"
    );
}

/// P2: bootstrap rejected (401) — leader AND waiters all observe
/// `AuthFailed`, never a downgraded `Internal`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn singleflight_auth_failure_classification_is_shared() {
    use wiremock::ResponseTemplate;

    let errors =
        concurrent_failed_mint_errors(ResponseTemplate::new(401).set_body_string("unauthorized"))
            .await;
    assert_all_callers_share_classification(
        &errors,
        |e| matches!(e, ServiceJwtError::AuthFailed(_)),
        "AuthFailed",
    );
}

/// P2: token-service returns a shapeless 200 — leader AND waiters all
/// observe `ParseFailed` with identical diagnostics.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn singleflight_parse_failure_classification_is_shared() {
    use wiremock::ResponseTemplate;

    let errors = concurrent_failed_mint_errors(
        ResponseTemplate::new(200).set_body_json(serde_json::json!({"unexpected": "shape"})),
    )
    .await;
    assert_all_callers_share_classification(
        &errors,
        |e| matches!(e, ServiceJwtError::ParseFailed(_)),
        "ParseFailed",
    );
}

/// P2: token-service request fails (HTTP 500 through `error_for_status`) —
/// the leader keeps the original reqwest-backed
/// `TokenServiceUnavailable`; each waiter reconstructs the SAME transport
/// classification as `TokenServiceUnavailableMessage` (`reqwest::Error` is
/// not cloneable and has no public constructor) with the same Display
/// prefix and diagnostics. Exactly one mint happened, so exactly one caller
/// holds the leader form and all others hold the waiter form.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn singleflight_transport_failure_classification_is_shared() {
    use wiremock::ResponseTemplate;

    let errors =
        concurrent_failed_mint_errors(ResponseTemplate::new(500).set_body_string("boom")).await;
    let leader_form = errors
        .iter()
        .filter(|e| matches!(e, ServiceJwtError::TokenServiceUnavailable(_)))
        .count();
    let waiter_form = errors
        .iter()
        .filter(|e| matches!(e, ServiceJwtError::TokenServiceUnavailableMessage(_)))
        .count();
    assert_eq!(
        leader_form + waiter_form,
        errors.len(),
        "every caller must be transport-classified, got: {errors:?}"
    );
    assert_eq!(
        leader_form, 1,
        "exactly the leader holds the original reqwest-backed variant"
    );
    assert_eq!(
        waiter_form,
        errors.len() - 1,
        "every waiter reconstructs the same transport classification"
    );
    // Same Display prefix and same diagnostics: classification-identical
    // output for leader and waiters.
    let first = errors[0].to_string();
    assert!(
        errors.iter().all(|e| e.to_string() == first),
        "transport Display (classification + diagnostics) must be identical: {errors:?}"
    );
}
