//! InMemory-backed business tests for the prue menu config store (WP-1C-S4).
//! Zero DB / deterministic ordering / single-lock publish atomicity mirror.

use prue_backend::store::in_memory::InMemoryMenuConfigStore;
use prue_backend::store::{MenuConfigStore, NewMenuConfig};

fn draft(id: &str, version: i64, etag: &str) -> NewMenuConfig {
    NewMenuConfig {
        id: id.to_string(),
        version,
        name: format!("cfg-{id}"),
        description: None,
        routes_json: format!(r#"{{"id":"{id}"}}"#),
        routes_etag: etag.to_string(),
        created_by: None,
    }
}

#[tokio::test]
async fn duplicate_version_is_rejected() {
    let store = InMemoryMenuConfigStore::new();
    store.insert_draft(&draft("a", 1, "e1")).await.unwrap();
    let err = store
        .insert_draft(&draft("b", 1, "e2"))
        .await
        .expect_err("dup version");
    assert!(matches!(
        err,
        prue_backend::store::MenuConfigStoreError::Backend(_)
    ));
    // 软删后 version 仍不可复用（UNIQUE 全表含软删行）
    store.soft_delete("a").await.unwrap();
    assert!(store.insert_draft(&draft("c", 1, "e3")).await.is_err());
}

#[tokio::test]
async fn update_draft_optimistic_lock_mirror() {
    let store = InMemoryMenuConfigStore::new();
    store.insert_draft(&draft("a", 1, "etag-0")).await.unwrap();
    assert!(!store
        .update_draft("a", "x".into(), None, "{}".into(), "e1".into(), "stale")
        .await
        .unwrap());
    assert!(store
        .update_draft("a", "x".into(), None, "{}".into(), "e1".into(), "etag-0")
        .await
        .unwrap());
    assert_eq!(store.get("a").await.unwrap().unwrap().routes_etag, "e1");
    // 已软删行不可 update（WHERE deleted_at IS NULL）
    store.soft_delete("a").await.unwrap();
    assert!(!store
        .update_draft("a", "y".into(), None, "{}".into(), "e2".into(), "e1")
        .await
        .unwrap());
}

#[tokio::test]
async fn publish_switch_is_atomic_and_single_winner() {
    let store = InMemoryMenuConfigStore::new();
    store.insert_draft(&draft("a", 1, "ea")).await.unwrap();
    store.insert_draft(&draft("b", 2, "eb")).await.unwrap();

    store.publish("a").await.unwrap();
    assert!(store.get("a").await.unwrap().unwrap().is_active);
    assert!(!store.get("b").await.unwrap().unwrap().is_active);

    // 发布 b 后 a 熄灭（无双重激活窗口）
    store.publish("b").await.unwrap();
    assert!(!store.get("a").await.unwrap().unwrap().is_active);
    assert!(store.get("b").await.unwrap().unwrap().is_active);
    assert_eq!(
        store.active_routes().await.unwrap().as_deref(),
        Some(r#"{"id":"b"}"#)
    );

    // publish 未知 id：全量熄灭仍发生（SQL 臂同语义——UPDATE ... WHERE id 无匹配不报错）
    store.publish("ghost").await.unwrap();
    assert_eq!(store.active_routes().await.unwrap(), None);
}

#[tokio::test]
async fn soft_delete_semantics_and_version_never_rewinds() {
    let store = InMemoryMenuConfigStore::new();
    store.insert_draft(&draft("a", 3, "e")).await.unwrap();
    assert_eq!(store.max_version().await.unwrap(), 3);
    assert!(store.soft_delete("a").await.unwrap());
    assert!(store.get("a").await.unwrap().is_none());
    assert!(store.list().await.unwrap().is_empty());
    assert_eq!(store.max_version().await.unwrap(), 3, "version 不回退");
    assert!(!store.soft_delete("a").await.unwrap(), "重复软删 false");
}

#[tokio::test]
async fn forced_error_surfaces_as_backend_error() {
    let store = InMemoryMenuConfigStore::new();
    store.set_forced_error(Some("injected".into()));
    assert!(store.list().await.is_err());
    assert!(store.get("x").await.is_err());
    assert!(store.insert_draft(&draft("x", 1, "e")).await.is_err());
    assert!(store.max_version().await.is_err());
    store.set_forced_error(None);
    assert_eq!(store.max_version().await.unwrap(), 0);
}
