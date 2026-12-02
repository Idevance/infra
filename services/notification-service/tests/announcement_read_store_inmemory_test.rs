//! InMemory-backed business tests for the notification read view (WP-1C-S3).
//!
//! Zero DB / zero sleep / deterministic `ManualClock` expiry boundaries.
//! One isolated store per test case.

use chrono::Utc;
use notification_service::store::in_memory::{InMemoryAnnouncementReadStore, SeedAnnouncement};
use notification_service::store::{AnnouncementReadStore, ReadOutcome};

/// Timestamps are anchored to the `ManualClock` epoch (2026-01-01T00:00:00Z)
/// so `advance_secs` can walk expiry boundaries deterministically.
fn base_ts(secs: i64) -> chrono::DateTime<Utc> {
    chrono::DateTime::<Utc>::from_timestamp(1_767_225_600 + secs, 0).expect("valid timestamp")
}

fn ann(id: i64, expire_at: Option<chrono::DateTime<Utc>>, pinned: bool) -> SeedAnnouncement {
    SeedAnnouncement {
        id,
        tenant_id: 1,
        title: format!("ann-{id}"),
        body: "body".to_string(),
        publish_at: base_ts(0),
        expire_at,
        pinned,
        popover: false,
        status: "published".to_string(),
        created_by: "t".to_string(),
        created_at: base_ts(0),
    }
}

#[tokio::test]
async fn expire_boundary_is_strict_inequality() {
    // SQL: expire_at > NOW() — an announcement expiring exactly at `now` is
    // already expired. Advanced deterministically, no sleep.
    let (store, clock) = InMemoryAnnouncementReadStore::with_manual_clock();
    store.seed_announcement(ann(1, Some(base_ts(100)), false));
    store.seed_delivery(1, "u1");

    // before expiry
    assert_eq!(store.unread_count("u1", 1).await.unwrap(), 1);
    clock.advance_secs(99);
    assert_eq!(
        store.unread_count("u1", 1).await.unwrap(),
        1,
        "expire_at-1s 仍可见"
    );

    // exactly at expiry: strict > means expired
    clock.advance_secs(1); // now == expire_at
    assert_eq!(
        store.unread_count("u1", 1).await.unwrap(),
        0,
        "expire_at == now 必须判为过期（严格不等式）"
    );
    assert_eq!(
        store.mark_delivered_read(1, "u1", 1).await.unwrap(),
        ReadOutcome::Inaccessible
    );

    // active=false 的历史视图仍含已过期公告
    let (_, total) = store
        .list_for_user("u1", 1, None, false, 1, 50)
        .await
        .unwrap();
    assert_eq!(total, 1);
    let (_, total_active) = store
        .list_for_user("u1", 1, None, true, 1, 50)
        .await
        .unwrap();
    assert_eq!(total_active, 0);
}

#[tokio::test]
async fn listing_order_and_read_backfill() {
    let store = InMemoryAnnouncementReadStore::with_system_clock();
    // same publish_at & pinned → id DESC tie-break
    store.seed_announcement(ann(11, None, false));
    store.seed_announcement(ann(12, None, false));
    store.seed_announcement(ann(13, None, true)); // pinned tops both
    for id in [11, 12, 13] {
        store.seed_delivery(id, "u1");
    }
    store.seed_delivery(99, "u1"); // delivered but nonexistent announcement must not crash
    store.seed_announcement(ann(14, None, false));
    store.seed_delivery(14, "u2"); // other user's delivery must not leak

    let (items, total) = store
        .list_for_user("u1", 1, None, true, 1, 50)
        .await
        .unwrap();
    assert_eq!(total, 3);
    assert_eq!(
        items.iter().map(|a| a.id).collect::<Vec<_>>(),
        vec![13, 12, 11]
    );

    store.mark_delivered_read(11, "u1", 1).await.unwrap();
    let (items, _) = store
        .list_for_user("u1", 1, None, true, 1, 50)
        .await
        .unwrap();
    assert!(items.iter().find(|a| a.id == 11).unwrap().read);
    assert!(!items.iter().find(|a| a.id == 12).unwrap().read);
}

#[tokio::test]
async fn mark_all_read_upsert_affected_semantics() {
    let store = InMemoryAnnouncementReadStore::with_system_clock();
    for id in [1, 2, 3] {
        store.seed_announcement(ann(id, None, false));
        store.seed_delivery(id, "u1");
    }
    store.seed_delivery(3, "u2");

    // first run marks 3 rows
    assert_eq!(store.mark_all_read("u1", 1).await.unwrap(), 3);
    // repeat: upsert affected = 0
    assert_eq!(store.mark_all_read("u1", 1).await.unwrap(), 0);
    assert_eq!(store.unread_count("u1", 1).await.unwrap(), 0);
    // u2 unaffected
    assert_eq!(store.unread_count("u2", 1).await.unwrap(), 1);
}

#[tokio::test]
async fn mark_delivered_read_states_drive_unread_count() {
    let store = InMemoryAnnouncementReadStore::with_system_clock();
    store.seed_announcement(ann(1, None, false));
    store.seed_announcement(ann(2, None, false));
    store.seed_delivery(1, "u1");
    store.seed_delivery(2, "u1");

    assert_eq!(store.unread_count("u1", 1).await.unwrap(), 2);
    assert_eq!(
        store.mark_delivered_read(1, "u1", 1).await.unwrap(),
        ReadOutcome::NewlyRead
    );
    assert_eq!(store.unread_count("u1", 1).await.unwrap(), 1);
    assert_eq!(
        store.mark_delivered_read(1, "u1", 1).await.unwrap(),
        ReadOutcome::AlreadyRead
    );
    assert_eq!(store.unread_count("u1", 1).await.unwrap(), 1);
    // undelivered → inaccessible
    store.seed_announcement(ann(3, None, false));
    assert_eq!(
        store.mark_delivered_read(3, "u1", 1).await.unwrap(),
        ReadOutcome::Inaccessible
    );
    assert_eq!(store.unread_count("u1", 1).await.unwrap(), 1);
}

#[tokio::test]
async fn cross_tenant_isolation() {
    let store = InMemoryAnnouncementReadStore::with_system_clock();
    let mut other = ann(1, None, false);
    other.tenant_id = 2;
    store.seed_announcement(other);
    store.seed_delivery(1, "u1");

    // tenant 1 view: nothing
    assert_eq!(store.unread_count("u1", 1).await.unwrap(), 0);
    let (_, total) = store
        .list_for_user("u1", 1, None, true, 1, 50)
        .await
        .unwrap();
    assert_eq!(total, 0);
    assert_eq!(
        store.mark_delivered_read(1, "u1", 1).await.unwrap(),
        ReadOutcome::Inaccessible
    );
    // tenant 2 view: visible and readable
    assert_eq!(store.unread_count("u1", 2).await.unwrap(), 1);
    assert_eq!(
        store.mark_delivered_read(1, "u1", 2).await.unwrap(),
        ReadOutcome::NewlyRead
    );
}

#[tokio::test]
async fn forced_error_surfaces_as_backend_error() {
    let store = InMemoryAnnouncementReadStore::with_system_clock();
    store.set_forced_error(Some("injected".into()));

    assert!(store
        .list_for_user("u1", 1, None, true, 1, 10)
        .await
        .is_err());
    assert!(store.unread_count("u1", 1).await.is_err());
    assert!(store.mark_all_read("u1", 1).await.is_err());
    assert!(store.mark_delivered_read(1, "u1", 1).await.is_err());

    store.set_forced_error(None);
    assert_eq!(store.unread_count("u1", 1).await.unwrap(), 0);
}
