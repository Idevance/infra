//! Pure in-memory business logic tests for `token-service` (L2).
//!
//! - Zero MySQL / disk / network dependencies
//! - Zero `sleep` calls: all TTL and expiry assertions use `ManualClock`
//! - Isolated `InMemoryTokenStore` instance per test

use chrono::Duration;
use token_service::service::{auth_code_svc, refresh_svc, revoke_svc};
use token_service::store::in_memory::InMemoryTokenStore;
use token_service::store::TokenStoreError;

#[tokio::test]
async fn revoke_normal_flow() {
    let (store, _clock) = InMemoryTokenStore::with_manual_clock();
    revoke_svc::revoke_with_store(&store, "jti-1", 3600)
        .await
        .unwrap();
    assert!(revoke_svc::is_revoked_with_store(&store, "jti-1")
        .await
        .unwrap());
}

#[tokio::test]
async fn revoke_duplicate_is_idempotent_and_preserves_original_expiry() {
    let (store, clock) = InMemoryTokenStore::with_manual_clock();
    revoke_svc::revoke_with_store(&store, "jti-dup", 10)
        .await
        .unwrap();
    // Duplicate revoke with a longer TTL must succeed as an idempotent no-op
    // (mirroring SQL duplicate-PK behavior where the original row stays).
    revoke_svc::revoke_with_store(&store, "jti-dup", 3600)
        .await
        .unwrap();
    assert!(revoke_svc::is_revoked_with_store(&store, "jti-dup")
        .await
        .unwrap());

    clock.advance_secs(10);
    assert!(
        !revoke_svc::is_revoked_with_store(&store, "jti-dup")
            .await
            .unwrap(),
        "original 10s expiry should be preserved on duplicate insert"
    );
}

#[tokio::test]
async fn revoke_unknown_token_returns_false() {
    let (store, _clock) = InMemoryTokenStore::with_manual_clock();
    assert!(!revoke_svc::is_revoked_with_store(&store, "missing-jti")
        .await
        .unwrap());
}

#[tokio::test]
async fn refresh_marker_create_and_query() {
    let (store, _clock) = InMemoryTokenStore::with_manual_clock();
    assert!(!refresh_svc::is_marked_with_store(&store, "rt-1")
        .await
        .unwrap());
    refresh_svc::mark_with_store(&store, "rt-1", 3600)
        .await
        .unwrap();
    assert!(refresh_svc::is_marked_with_store(&store, "rt-1")
        .await
        .unwrap());
}

#[tokio::test]
async fn refresh_marker_duplicate_is_idempotent() {
    let (store, _clock) = InMemoryTokenStore::with_manual_clock();
    refresh_svc::mark_with_store(&store, "rt-dup", 3600)
        .await
        .unwrap();
    refresh_svc::mark_with_store(&store, "rt-dup", 3600)
        .await
        .unwrap();
    assert!(refresh_svc::is_marked_with_store(&store, "rt-dup")
        .await
        .unwrap());
}

#[tokio::test]
async fn refresh_marker_expires_with_manual_clock() {
    let (store, clock) = InMemoryTokenStore::with_manual_clock();
    refresh_svc::mark_with_store(&store, "rt-exp", 60)
        .await
        .unwrap();
    clock.advance_secs(59);
    assert!(refresh_svc::is_marked_with_store(&store, "rt-exp")
        .await
        .unwrap());
    clock.advance_secs(1);
    assert!(!refresh_svc::is_marked_with_store(&store, "rt-exp")
        .await
        .unwrap());
}

#[tokio::test]
async fn auth_code_create_and_consume_once() {
    let (store, _clock) = InMemoryTokenStore::with_manual_clock();
    auth_code_svc::save_with_store(&store, "code-1", "user-42", 300)
        .await
        .unwrap();
    let user = auth_code_svc::consume_with_store(&store, "code-1")
        .await
        .unwrap();
    assert_eq!(user.as_deref(), Some("user-42"));
}

#[tokio::test]
async fn auth_code_repeat_consume_returns_none() {
    let (store, _clock) = InMemoryTokenStore::with_manual_clock();
    auth_code_svc::save_with_store(&store, "code-2", "user-2", 300)
        .await
        .unwrap();
    let first = auth_code_svc::consume_with_store(&store, "code-2")
        .await
        .unwrap();
    let second = auth_code_svc::consume_with_store(&store, "code-2")
        .await
        .unwrap();
    assert_eq!(first.as_deref(), Some("user-2"));
    assert_eq!(second, None);
}

#[tokio::test]
async fn auth_code_unknown_returns_none() {
    let (store, _clock) = InMemoryTokenStore::with_manual_clock();
    let res = auth_code_svc::consume_with_store(&store, "unknown-code")
        .await
        .unwrap();
    assert_eq!(res, None);
}

#[tokio::test]
async fn auth_code_concurrent_consume_allows_exactly_one_winner() {
    let (store, _clock) = InMemoryTokenStore::with_manual_clock();
    auth_code_svc::save_with_store(&store, "code-race", "user-race", 300)
        .await
        .unwrap();

    let mut handles = Vec::with_capacity(16);
    for _ in 0..16 {
        let s = store.clone();
        handles.push(tokio::spawn(async move {
            auth_code_svc::consume_with_store(&s, "code-race")
                .await
                .unwrap()
        }));
    }

    let mut winners = 0usize;
    for h in handles {
        if let Some(uid) = h.await.unwrap() {
            assert_eq!(uid, "user-race");
            winners += 1;
        }
    }
    assert_eq!(winners, 1, "exactly one concurrent consumer must succeed");
}

#[tokio::test]
async fn ttl_boundaries_strict_greater_than_now() {
    let (store, clock) = InMemoryTokenStore::with_manual_clock();

    // ttl == 0 => expires_at == now => immediately expired (strict `expires_at > now`)
    revoke_svc::revoke_with_store(&store, "jti-zero", 0)
        .await
        .unwrap();
    refresh_svc::mark_with_store(&store, "rt-zero", 0)
        .await
        .unwrap();
    auth_code_svc::save_with_store(&store, "ac-zero", "u0", 0)
        .await
        .unwrap();
    assert!(!revoke_svc::is_revoked_with_store(&store, "jti-zero")
        .await
        .unwrap());
    assert!(!refresh_svc::is_marked_with_store(&store, "rt-zero")
        .await
        .unwrap());
    assert_eq!(
        auth_code_svc::consume_with_store(&store, "ac-zero")
            .await
            .unwrap(),
        None
    );

    // Negative TTL => immediately expired
    revoke_svc::revoke_with_store(&store, "jti-neg", -5)
        .await
        .unwrap();
    assert!(!revoke_svc::is_revoked_with_store(&store, "jti-neg")
        .await
        .unwrap());

    // Exact boundary: 1ms before expiry is valid, at exact expiry is invalid
    revoke_svc::revoke_with_store(&store, "jti-edge", 10)
        .await
        .unwrap();
    auth_code_svc::save_with_store(&store, "ac-edge", "u-edge", 10)
        .await
        .unwrap();
    clock.advance(Duration::milliseconds(9_999));
    assert!(revoke_svc::is_revoked_with_store(&store, "jti-edge")
        .await
        .unwrap());
    clock.advance(Duration::milliseconds(1));
    assert!(!revoke_svc::is_revoked_with_store(&store, "jti-edge")
        .await
        .unwrap());
    assert_eq!(
        auth_code_svc::consume_with_store(&store, "ac-edge")
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn error_mapping_propagates_backend_errors_consistently() {
    let (store, _clock) = InMemoryTokenStore::with_manual_clock();
    store.set_forced_error(Some("simulated backend outage".into()));

    let err = revoke_svc::revoke_with_store(&store, "jti-err", 60)
        .await
        .expect_err("forced error must propagate");
    match &err {
        TokenStoreError::Backend(msg) => assert_eq!(msg, "simulated backend outage"),
        other => panic!("expected Backend error, got {other:?}"),
    }

    let sqlx_err = err.into_sqlx_error();
    assert!(
        matches!(sqlx_err, sqlx::Error::Protocol(ref m) if m == "simulated backend outage"),
        "expected sqlx::Error::Protocol, got {sqlx_err:?}"
    );

    assert!(refresh_svc::mark_with_store(&store, "rt-err", 60)
        .await
        .is_err());
    assert!(auth_code_svc::consume_with_store(&store, "ac-err")
        .await
        .is_err());

    // Clearing forced error restores normal operation.
    store.set_forced_error(None);
    revoke_svc::revoke_with_store(&store, "jti-ok", 60)
        .await
        .unwrap();
    assert!(revoke_svc::is_revoked_with_store(&store, "jti-ok")
        .await
        .unwrap());
}

#[tokio::test]
async fn store_instances_are_isolated() {
    let (store_a, _) = InMemoryTokenStore::with_manual_clock();
    let (store_b, _) = InMemoryTokenStore::with_manual_clock();

    revoke_svc::revoke_with_store(&store_a, "shared-jti", 3600)
        .await
        .unwrap();
    assert!(revoke_svc::is_revoked_with_store(&store_a, "shared-jti")
        .await
        .unwrap());
    assert!(!revoke_svc::is_revoked_with_store(&store_b, "shared-jti")
        .await
        .unwrap());
}
