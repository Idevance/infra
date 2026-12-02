//! Shared contract test suite verifying behavioral parity between
//! `InMemoryOAuthClientStore` and `SqlOAuthClientStore` (MySQL).
//!
//! Documented dialect gaps excluded from this contract (see spec
//! `docs/superpowers/specs/2026-12-02-wp1c-s1-oauth-client-store-design.md` §3):
//! - MySQL `*_ai_ci` LIKE / comparison is case-insensitive; PG and InMemory
//!   are case-sensitive → no uppercase-keyword assertions.
//! - LIKE `\` default escape character is not emulated by the InMemory DP
//!   matcher → no `\`-containing keywords.
//! - MySQL reports 0 affected rows for no-change UPDATEs (including a
//!   same-second `updated_at`); PG/InMemory report row-exists semantics →
//!   "update with identical values" scenarios are not asserted.

mod common;

use token_service::models::oauth_client::Client;
use token_service::store::in_memory::InMemoryOAuthClientStore;
use token_service::store::{OAuthClientStore, SqlOAuthClientStore};

fn contract_client(id: &str, name: &str, status: &str) -> Client {
    Client {
        client_id: id.to_string(),
        client_secret_hash: format!("hash-{id}"),
        name: name.to_string(),
        permissions: vec!["token:issue".into(), "user:read".into()],
        grant_types: vec!["authorization_code".into()],
        access_token_ttl_sec: 3600,
        refresh_token_ttl_sec: 2592000,
        status: status.to_string(),
        user_id: Some("usr-contract".to_string()),
        expires_at: None,
    }
}

async fn assert_oauth_client_store_contract<S: OAuthClientStore + Sync>(store: &S) {
    // 1. find unknown -> None
    assert!(store.find("contract-oc-unknown").await.unwrap().is_none());

    // 2. insert -> find round-trip preserves JSON list fields & optionals
    store
        .insert(&contract_client("contract-oc-1", "Contract One", "active"))
        .await
        .unwrap();
    let c = store.find("contract-oc-1").await.unwrap().unwrap();
    assert_eq!(c.name, "Contract One");
    assert_eq!(c.permissions, vec!["token:issue", "user:read"]);
    assert_eq!(c.grant_types, vec!["authorization_code"]);
    assert_eq!(c.access_token_ttl_sec, 3600);
    assert_eq!(c.refresh_token_ttl_sec, 2592000);
    assert_eq!(c.status, "active");
    assert_eq!(c.user_id.as_deref(), Some("usr-contract"));
    assert!(c.expires_at.is_none());

    // 3. count reflects inserts
    assert!(store.count().await.unwrap() >= 1);

    // 4. duplicate insert is an error — exactly one concurrent winner
    let race_a = contract_client("contract-oc-race", "Race", "active");
    let race_b = contract_client("contract-oc-race", "Race", "active");
    let (r1, r2) = tokio::join!(store.insert(&race_a), store.insert(&race_b));
    // The duplicate surface is a duplicate-key error on SQL and a Backend
    // error on InMemory; both must surface as an error (variant parity is a
    // documented gap — the SQL duplicate-key variant cannot be produced
    // in-memory).
    let hits = [r1.is_ok(), r2.is_ok()].iter().filter(|x| **x).count();
    assert_eq!(hits, 1, "exactly one concurrent insert must win");

    // 5. list: keyword hits client_id (lowercase-only to stay clear of the
    //    ai_ci case-insensitivity gap)
    let (rows, total) = store.list(Some("oc-1"), None, 1, 50).await.unwrap();
    assert_eq!(total, 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].client_id, "contract-oc-1");

    // 6. list: status filter exact
    let (_, total_active) = store.list(None, Some("active"), 1, 50).await.unwrap();
    assert!(total_active >= 1);
    let (_, total_disabled) = store.list(None, Some("disabled"), 1, 50).await.unwrap();
    assert_eq!(total_disabled, 0);

    // 7. list: pagination clamp + total
    let (rows, total) = store.list(None, None, 2, 1).await.unwrap();
    assert!(total >= 2);
    assert_eq!(rows.len(), 1);

    // 8. update_fields: full-field update + unknown -> false
    let updated = store
        .update_fields(
            "contract-oc-1",
            "Renamed".to_string(),
            vec!["notify:send".to_string()],
            vec!["client_credentials".to_string()],
            7200,
            1800,
            "disabled".to_string(),
        )
        .await
        .unwrap();
    assert!(updated);
    let c = store.find("contract-oc-1").await.unwrap().unwrap();
    assert_eq!(c.name, "Renamed");
    assert_eq!(c.permissions, vec!["notify:send"]);
    assert_eq!(c.grant_types, vec!["client_credentials"]);
    assert_eq!(c.access_token_ttl_sec, 7200);
    assert_eq!(c.refresh_token_ttl_sec, 1800);
    assert_eq!(c.status, "disabled");
    assert!(!store
        .update_fields(
            "contract-oc-unknown",
            "x".to_string(),
            vec![],
            vec![],
            1,
            1,
            "active".to_string(),
        )
        .await
        .unwrap());

    // 9. update_secret_hash: rotate + unknown -> false
    assert!(store
        .update_secret_hash("contract-oc-1", "hash-rotated")
        .await
        .unwrap());
    assert_eq!(
        store
            .find("contract-oc-1")
            .await
            .unwrap()
            .unwrap()
            .client_secret_hash,
        "hash-rotated"
    );
    assert!(!store
        .update_secret_hash("contract-oc-unknown", "h")
        .await
        .unwrap());

    // 10. delete: exists -> true, gone -> find None, repeat -> false
    assert!(store.delete("contract-oc-race").await.unwrap());
    assert!(store.find("contract-oc-race").await.unwrap().is_none());
    assert!(!store.delete("contract-oc-race").await.unwrap());
}

#[tokio::test]
async fn contract_inmemory_oauth_client_store() {
    let store = InMemoryOAuthClientStore::new();
    assert_oauth_client_store_contract(&store).await;
}

#[tokio::test]
async fn contract_mysql_oauth_client_store() {
    let pool = common::spawn_mysql().await;
    let store = SqlOAuthClientStore::new(pool);
    assert_oauth_client_store_contract(&store).await;
}
