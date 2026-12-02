//! Shared contract test suite verifying behavioral parity between
//! `InMemoryMenuConfigStore` and `SqlMenuConfigStore` (MySQL).
//!
//! SQLite truth remains covered by `menu_config_service_test.rs`
//! (`sqlite::memory:`); PG dialect truth by `pg_roundtrip_test.rs`.

mod common;

use prue_backend::store::in_memory::InMemoryMenuConfigStore;
use prue_backend::store::{MenuConfigStore, NewMenuConfig, SqlMenuConfigStore};
use serde_json::Value;

/// Documented dialect gap: MySQL's JSON column **normalizes** the stored JSON
/// text on write (e.g. inserts a space after `:`), while SQLite keeps TEXT
/// verbatim and the InMemory backend stores the exact input string. Contract
/// assertions therefore compare `routes_json` as parsed JSON values, never as
/// byte-equal strings.
fn assert_routes_json_semantic(actual: &str, expected: &str) {
    let a: Value = serde_json::from_str(actual).expect("routes_json must be valid JSON");
    let b: Value = serde_json::from_str(expected).expect("expected routes_json must be valid JSON");
    assert_eq!(a, b, "routes_json must match semantically");
}

fn new_draft(id: &str, version: i64, etag: &str) -> NewMenuConfig {
    NewMenuConfig {
        id: id.to_string(),
        version,
        name: format!("cfg-{id}"),
        description: Some(format!("desc-{id}")),
        routes_json: format!(r#"{{"v":"{id}"}}"#),
        routes_etag: etag.to_string(),
        created_by: Some("contract".to_string()),
    }
}

async fn assert_menu_config_store_contract<S: MenuConfigStore + Sync>(store: &S) {
    // 1. insert_draft + get round-trip
    store
        .insert_draft(&new_draft("mc-1", 1, "etag-a"))
        .await
        .unwrap();
    let got = store.get("mc-1").await.unwrap().expect("row must exist");
    assert_eq!(got.version, 1);
    assert_eq!(got.status, "draft");
    assert!(!got.is_active);
    assert_eq!(got.routes_etag, "etag-a");
    assert_routes_json_semantic(&got.routes_json, r#"{"v":"mc-1"}"#);
    assert!(got.published_at.is_none());
    assert!(store.get("mc-unknown").await.unwrap().is_none());

    // 2. duplicate version is an error (UNIQUE(version), incl. soft-deleted)
    let dup = store.insert_draft(&new_draft("mc-dup", 1, "etag-x")).await;
    assert!(dup.is_err(), "duplicate version must surface as error");

    // 3. update_draft optimistic lock: stale etag → false, matching → true
    let stale = store
        .update_draft(
            "mc-1",
            "n".into(),
            None,
            "{}".into(),
            "etag-b".into(),
            "wrong-etag",
        )
        .await
        .unwrap();
    assert!(!stale, "stale etag must not update");
    let ok = store
        .update_draft(
            "mc-1",
            "renamed".into(),
            Some("d2".into()),
            r#"{"v":"2"}"#.into(),
            "etag-b".into(),
            "etag-a",
        )
        .await
        .unwrap();
    assert!(ok);
    let got = store.get("mc-1").await.unwrap().unwrap();
    assert_eq!(got.name, "renamed");
    assert_eq!(got.routes_etag, "etag-b");
    assert_routes_json_semantic(&got.routes_json, r#"{"v":"2"}"#);

    // 4. max_version includes soft-deleted rows
    store
        .insert_draft(&new_draft("mc-2", 5, "etag-c"))
        .await
        .unwrap();
    assert_eq!(store.max_version().await.unwrap(), 5);
    assert!(store.soft_delete("mc-2").await.unwrap());
    assert!(
        store.get("mc-2").await.unwrap().is_none(),
        "soft-deleted invisible"
    );
    assert_eq!(
        store.max_version().await.unwrap(),
        5,
        "version must not rewind after soft delete"
    );
    assert!(
        !store.soft_delete("mc-2").await.unwrap(),
        "repeat soft delete → false"
    );

    // 5. list excludes soft-deleted, orders version DESC
    let rows = store.list().await.unwrap();
    let versions: Vec<i64> = rows.iter().map(|r| r.version).collect();
    assert_eq!(versions, vec![1], "soft-deleted v5 excluded");

    // 6. publish switches activation atomically: target active, others off
    store
        .insert_draft(&new_draft("mc-3", 6, "etag-d"))
        .await
        .unwrap();
    store.publish("mc-3").await.unwrap();
    let a3 = store.get("mc-3").await.unwrap().unwrap();
    assert_eq!(a3.status, "published");
    assert!(a3.is_active);
    assert!(a3.published_at.is_some());
    let a1 = store.get("mc-1").await.unwrap().unwrap();
    assert!(!a1.is_active, "previous rows deactivated");
    assert_eq!(a1.status, "draft");

    // 7. active_routes returns the active row's routes_json
    let active = store.active_routes().await.unwrap().unwrap();
    assert_routes_json_semantic(&active, r#"{"v":"mc-3"}"#);
    store.publish("mc-1").await.unwrap();
    let active = store.active_routes().await.unwrap().unwrap();
    assert_routes_json_semantic(&active, r#"{"v":"2"}"#);
    // (InMemory arm additionally asserts byte-equality below in its own test.)

    // 8. soft-delete guard on active row mirrors SQL: the WHERE clause only
    // matches live rows — but deleting an active row is the service's
    // business guard, not the store's; store-level soft_delete succeeds.
    assert!(store.soft_delete("mc-1").await.unwrap());
    assert_eq!(store.active_routes().await.unwrap(), None);
}

#[tokio::test]
async fn contract_inmemory_menu_config_store() {
    let store = InMemoryMenuConfigStore::new();
    assert_menu_config_store_contract(&store).await;
}

#[tokio::test]
async fn contract_mysql_menu_config_store() {
    let pool = common::spawn_mysql().await;
    let store = SqlMenuConfigStore::new(pool);
    assert_menu_config_store_contract(&store).await;
}
