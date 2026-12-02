//! Shared contract test suite verifying behavioral parity between
//! `InMemoryAnnouncementReadStore` and `SqlAnnouncementReadStore` (MySQL).
//!
//! Clock note: `expire_at` values are relative to `Utc::now()` so both arms
//! agree — the SQL predicates are evaluated with database-side `NOW()`
//! (session pinned to UTC) and the InMemory arm with `SystemClock`.

#[allow(dead_code)]
mod common;

use chrono::{Duration, Utc};
use notification_service::store::in_memory::{InMemoryAnnouncementReadStore, SeedAnnouncement};
use notification_service::store::{AnnouncementReadStore, ReadOutcome, SqlAnnouncementReadStore};

async fn seed_dataset_mem(store: &InMemoryAnnouncementReadStore) {
    let now = Utc::now();
    let t = |mins: i64| now + Duration::minutes(mins);
    let ann = |id, tenant_id, publish_min, expire, pinned, status: &str| SeedAnnouncement {
        id,
        tenant_id,
        title: format!("ann-{id}"),
        body: format!("body-{id}"),
        publish_at: t(publish_min),
        expire_at: expire,
        pinned,
        popover: false,
        status: status.to_string(),
        created_by: "seed".to_string(),
        created_at: t(publish_min),
    };

    // tenant 1
    store.seed_announcement(ann(101, 1, -180, None, true, "published"));
    store.seed_announcement(ann(102, 1, -120, None, false, "published"));
    store.seed_announcement(ann(103, 1, -120, Some(t(60)), false, "published")); // unexpired
    store.seed_announcement(ann(104, 1, -240, Some(t(-60)), false, "published")); // expired
    store.seed_announcement(ann(105, 1, -60, None, false, "draft")); // invisible
    store.seed_announcement(ann(106, 1, -60, None, false, "revoked")); // invisible
    store.seed_announcement(ann(107, 1, -60, None, true, "published"));
    // tenant 2
    store.seed_announcement(ann(201, 2, -120, None, false, "published"));

    // deliveries
    for (aid, user) in [
        (101, "u1"),
        (101, "u2"),
        (102, "u1"),
        (103, "u1"),
        (104, "u1"),
        (105, "u1"),
        (106, "u1"),
        (107, "u1"),
        (201, "u1"),
    ] {
        store.seed_delivery(aid, user);
    }
    // Pre-existing read: u1 has already read 101.
    assert_eq!(
        store.mark_delivered_read(101, "u1", 1).await.unwrap(),
        ReadOutcome::NewlyRead
    );
}

async fn seed_dataset_sql(pool: &sqlx::MySqlPool) {
    let now = Utc::now();
    let t = |mins: i64| (now + Duration::minutes(mins)).naive_utc();
    let anns = [
        (
            101i64,
            1i64,
            -180i64,
            Option::<chrono::NaiveDateTime>::None,
            true,
            "published",
        ),
        (102, 1, -120, None, false, "published"),
        (103, 1, -120, Some(t(60)), false, "published"),
        (104, 1, -240, Some(t(-60)), false, "published"),
        (105, 1, -60, None, false, "draft"),
        (106, 1, -60, None, false, "revoked"),
        (107, 1, -60, None, true, "published"),
        (201, 2, -120, None, false, "published"),
    ];
    for (id, tenant, pub_min, expire, pinned, status) in anns {
        sqlx::query(
            "INSERT INTO ntf_announcements \
             (id, tenant_id, title, body, publish_at, expire_at, pinned, popover, status, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'seed', ?)",
        )
        .bind(id)
        .bind(tenant)
        .bind(format!("ann-{id}"))
        .bind(format!("body-{id}"))
        .bind(t(pub_min))
        .bind(expire)
        .bind(pinned)
        .bind(false)
        .bind(status)
        .bind(t(pub_min))
        .execute(pool)
        .await
        .expect("seed announcement");
    }
    let deliveries = [
        (101i64, "u1"),
        (101, "u2"),
        (102, "u1"),
        (103, "u1"),
        (104, "u1"),
        (105, "u1"),
        (106, "u1"),
        (107, "u1"),
        (201, "u1"),
    ];
    for (aid, user) in deliveries {
        sqlx::query("INSERT INTO ntf_announcement_deliveries (announcement_id, user_id, delivered_at) VALUES (?, ?, ?)")
            .bind(aid)
            .bind(user)
            .bind(now.naive_utc())
            .execute(pool)
            .await
            .expect("seed delivery");
    }
    // Pre-existing read: u1 has already read 101.
    sqlx::query(
        "INSERT INTO ntf_announcement_reads (announcement_id, user_id, read_at) VALUES (?, ?, ?)",
    )
    .bind(101)
    .bind("u1")
    .bind(now.naive_utc())
    .execute(pool)
    .await
    .expect("seed read");
}

async fn assert_read_store_contract<S: AnnouncementReadStore + Sync>(store: &S) {
    // 1. list (active=false): delivered + published only → 101/102/103/104/107.
    let (items, total) = store
        .list_for_user("u1", 1, None, false, 1, 50)
        .await
        .unwrap();
    assert_eq!(
        total, 5,
        "draft/revoked invisible, expired published visible when active=false"
    );
    assert_eq!(items.len(), 5);
    // Ordering: pinned DESC, publish_at DESC, id DESC.
    assert_eq!(items[0].id, 107, "newest pinned first");
    assert_eq!(items[1].id, 101, "older pinned second");
    assert_eq!(items[2].id, 103, "publish_at DESC then id DESC");
    assert_eq!(items[3].id, 102);
    assert_eq!(items[4].id, 104);
    // read back-fill: only 101 is pre-read in the dataset.
    assert!(
        items.iter().all(|a| a.read == (a.id == 101)),
        "only 101 must carry read=true, got {:?}",
        items.iter().map(|a| (a.id, a.read)).collect::<Vec<_>>()
    );

    // 2. active=true drops expired 104.
    let (_, total_active) = store
        .list_for_user("u1", 1, None, true, 1, 50)
        .await
        .unwrap();
    assert_eq!(total_active, 4);

    // 3. pinned=Some(true) exact filter.
    let (items, total) = store
        .list_for_user("u1", 1, Some(true), false, 1, 50)
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!([items[0].id, items[1].id], [107, 101]);

    // 4. pagination: page 2 of size 2 over the active=true view (4 items).
    let (items, total) = store
        .list_for_user("u1", 1, None, true, 2, 2)
        .await
        .unwrap();
    assert_eq!(total, 4);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].id, 103, "id DESC tie-break over same publish_at");
    assert_eq!(items[1].id, 102);

    // 5. cross-tenant isolation: tenant 2 view only shows 201.
    let (items, total) = store
        .list_for_user("u1", 2, None, false, 1, 50)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(items[0].id, 201);

    // 6. unread_count: active published unread for u1/tenant1 = 102/103/107.
    assert_eq!(store.unread_count("u1", 1).await.unwrap(), 3);

    // 7. mark_delivered_read three states.
    assert_eq!(
        store.mark_delivered_read(102, "u1", 1).await.unwrap(),
        ReadOutcome::NewlyRead
    );
    assert_eq!(
        store.mark_delivered_read(102, "u1", 1).await.unwrap(),
        ReadOutcome::AlreadyRead
    );
    // expired → inaccessible (and no read row written)
    assert_eq!(
        store.mark_delivered_read(104, "u1", 1).await.unwrap(),
        ReadOutcome::Inaccessible
    );
    // draft / revoked → inaccessible
    assert_eq!(
        store.mark_delivered_read(105, "u1", 1).await.unwrap(),
        ReadOutcome::Inaccessible
    );
    assert_eq!(
        store.mark_delivered_read(106, "u1", 1).await.unwrap(),
        ReadOutcome::Inaccessible
    );
    // cross-tenant delivery → inaccessible
    assert_eq!(
        store.mark_delivered_read(201, "u1", 1).await.unwrap(),
        ReadOutcome::Inaccessible
    );
    // unknown id → inaccessible
    assert_eq!(
        store.mark_delivered_read(999, "u1", 1).await.unwrap(),
        ReadOutcome::Inaccessible
    );

    // 8. unread_count reflects the new read state (102 now read → 2).
    assert_eq!(store.unread_count("u1", 1).await.unwrap(), 2);

    // 9. mark_all_read: u2 has only 101 delivered & unread → affected 1; repeat → 0.
    assert_eq!(store.mark_all_read("u2", 1).await.unwrap(), 1);
    assert_eq!(store.mark_all_read("u2", 1).await.unwrap(), 0);
    assert_eq!(store.unread_count("u2", 1).await.unwrap(), 0);

    // 10. list read back-fill after reads: u1 sees 102.read = true.
    let (items, _) = store
        .list_for_user("u1", 1, None, false, 1, 50)
        .await
        .unwrap();
    let read_102 = items.iter().find(|a| a.id == 102).unwrap();
    assert!(read_102.read);
    let unread_103 = items.iter().find(|a| a.id == 103).unwrap();
    assert!(!unread_103.read);
}

#[tokio::test]
async fn contract_inmemory_announcement_read_store() {
    let store = InMemoryAnnouncementReadStore::with_system_clock();
    seed_dataset_mem(&store).await;
    assert_read_store_contract(&store).await;
}

#[tokio::test]
async fn contract_mysql_announcement_read_store() {
    let h = common::spawn_db().await;
    let pool = common::mysql_pool(&h.db);
    seed_dataset_sql(&pool).await;
    let store = SqlAnnouncementReadStore::new(h.db.pool.clone());
    assert_read_store_contract(&store).await;
}
