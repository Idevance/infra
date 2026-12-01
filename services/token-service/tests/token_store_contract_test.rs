//! Shared contract test suite verifying behavioral parity between
//! `InMemoryTokenStore` and `SqlTokenStore` (MySQL).

mod common;

use token_service::service::{auth_code_svc, refresh_svc, revoke_svc};
use token_service::store::in_memory::InMemoryTokenStore;
use token_service::store::{SqlTokenStore, TokenStore};

async fn assert_token_store_contract<S: TokenStore + Clone + Send + Sync + 'static>(store: S) {
    // 1. Revoke: unknown -> false; revoke -> true; duplicate revoke -> idempotent
    assert!(
        !revoke_svc::is_revoked_with_store(&store, "contract-jti-unknown")
            .await
            .unwrap()
    );
    revoke_svc::revoke_with_store(&store, "contract-jti-1", 3600)
        .await
        .unwrap();
    revoke_svc::revoke_with_store(&store, "contract-jti-1", 3600)
        .await
        .unwrap();
    assert!(revoke_svc::is_revoked_with_store(&store, "contract-jti-1")
        .await
        .unwrap());

    // Negative TTL is immediately expired on both implementations
    revoke_svc::revoke_with_store(&store, "contract-jti-expired", -5)
        .await
        .unwrap();
    assert!(
        !revoke_svc::is_revoked_with_store(&store, "contract-jti-expired")
            .await
            .unwrap()
    );

    // 2. Refresh marker: unknown -> false; mark -> true; duplicate -> idempotent; negative TTL -> false
    assert!(
        !refresh_svc::is_marked_with_store(&store, "contract-rt-unknown")
            .await
            .unwrap()
    );
    refresh_svc::mark_with_store(&store, "contract-rt-1", 3600)
        .await
        .unwrap();
    refresh_svc::mark_with_store(&store, "contract-rt-1", 3600)
        .await
        .unwrap();
    assert!(refresh_svc::is_marked_with_store(&store, "contract-rt-1")
        .await
        .unwrap());

    refresh_svc::mark_with_store(&store, "contract-rt-expired", -5)
        .await
        .unwrap();
    assert!(
        !refresh_svc::is_marked_with_store(&store, "contract-rt-expired")
            .await
            .unwrap()
    );

    // 3. Auth code: unknown -> None; save + duplicate save -> idempotent; consume once -> Some; repeat -> None
    assert_eq!(
        auth_code_svc::consume_with_store(&store, "contract-ac-unknown")
            .await
            .unwrap(),
        None
    );
    auth_code_svc::save_with_store(&store, "contract-ac-1", "user-contract", 3600)
        .await
        .unwrap();
    auth_code_svc::save_with_store(&store, "contract-ac-1", "user-contract", 3600)
        .await
        .unwrap();
    assert_eq!(
        auth_code_svc::consume_with_store(&store, "contract-ac-1")
            .await
            .unwrap()
            .as_deref(),
        Some("user-contract")
    );
    assert_eq!(
        auth_code_svc::consume_with_store(&store, "contract-ac-1")
            .await
            .unwrap(),
        None
    );

    // Negative TTL auth code cannot be consumed
    auth_code_svc::save_with_store(&store, "contract-ac-expired", "user-exp", -5)
        .await
        .unwrap();
    assert_eq!(
        auth_code_svc::consume_with_store(&store, "contract-ac-expired")
            .await
            .unwrap(),
        None
    );

    // 4. Concurrent consume: exactly one winner
    auth_code_svc::save_with_store(&store, "contract-ac-race", "user-race", 3600)
        .await
        .unwrap();
    let s1 = store.clone();
    let s2 = store.clone();
    let (r1, r2) = tokio::join!(
        auth_code_svc::consume_with_store(&s1, "contract-ac-race"),
        auth_code_svc::consume_with_store(&s2, "contract-ac-race"),
    );
    let hits = [r1.unwrap(), r2.unwrap()]
        .into_iter()
        .filter(|x| x.as_deref() == Some("user-race"))
        .count();
    assert_eq!(hits, 1, "exactly one concurrent consumer must win");
}

#[tokio::test]
async fn contract_inmemory_token_store() {
    let (store, _clock) = InMemoryTokenStore::with_manual_clock();
    assert_token_store_contract(store).await;
}

#[tokio::test]
async fn contract_mysql_token_store() {
    let pool = common::spawn_mysql().await;
    let store = SqlTokenStore::new(pool);
    assert_token_store_contract(store).await;
}
