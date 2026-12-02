//! Shared contract test suite verifying behavioral parity between
//! `InMemoryFileMetadataStore` and `SqlFileMetadataStore` (real MySQL).

#[allow(dead_code)]
mod common;

use chrono::{DateTime, Duration, TimeZone, Utc};
use digua_jwt_ctx::TenantScope;
use file_service::models::file_info::{FileInfo, QueryFiles};
use file_service::models::presign_url::PresignUrl;
use file_service::services::file::{get_file_info_with_store, query_files_with_store};
use file_service::store::in_memory::InMemoryFileMetadataStore;
use file_service::store::{FileMetadataQuery, FileMetadataStore, SqlFileMetadataStore};
use std::collections::HashSet;

fn base_time() -> DateTime<Utc> {
    // Whole-second timestamp so MySQL DATETIME (second precision) matches
    // InMemory DateTime<Utc> without sub-second truncation ambiguity.
    Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0)
        .single()
        .expect("valid base timestamp")
}

fn contract_dataset() -> Vec<FileInfo> {
    let mut rows = Vec::new();
    let mut push =
        |id: &str, minute: i64, tenant_id: i64, user_id: Option<&str>, filename: &str| {
            let ts = base_time() + Duration::minutes(minute);
            rows.push(FileInfo {
                id: id.to_string(),
                filename: filename.to_string(),
                content_type: Some("text/plain".to_string()),
                size: 100 + minute,
                hash: Some(format!("hash-{id}")),
                storage_path: format!("contract/{id}"),
                tenant_id,
                user_id: user_id.map(str::to_string),
                is_temporary: false,
                expires_at: None,
                created_at: ts,
                updated_at: ts,
                url: String::new(),
            });
        };

    // Tenant 1: 7 rows with strictly increasing timestamps (minutes 1..=7)
    // u1×3 alpha.txt (1..=3), u1×2 beta.txt (4..=5), u2×2 alpha.txt (6..=7)
    for n in 1..=3 {
        push(&format!("c-t1-u1-a-{n}"), n, 1, Some("u1"), "alpha.txt");
    }
    for n in 4..=5 {
        push(&format!("c-t1-u1-b-{n}"), n, 1, Some("u1"), "beta.txt");
    }
    for n in 6..=7 {
        push(&format!("c-t1-u2-a-{n}"), n, 1, Some("u2"), "alpha.txt");
    }
    // Tenant 2: 4 rows (minutes 11..=14)
    for n in 1..=4 {
        push(
            &format!("c-t2-u1-a-{n}"),
            10 + n,
            2,
            Some("u1"),
            "alpha.txt",
        );
    }
    rows
}

fn q(
    tenant_id: Option<&str>,
    user_id: Option<&str>,
    filename: Option<&str>,
    page: Option<u32>,
    size: Option<u32>,
) -> QueryFiles {
    QueryFiles {
        tenant_id: tenant_id.map(str::to_string),
        user_id: user_id.map(str::to_string),
        filename: filename.map(str::to_string),
        page,
        size,
    }
}

async fn assert_file_metadata_store_contract<S: FileMetadataStore + Sync>(store: &S) {
    let t1 = TenantScope::Single(1);
    let t2 = TenantScope::Single(2);
    let ct = TenantScope::CrossTenant;

    // 1. Tenant isolation on query_files: Single sees only own tenant and ignores client tenant_id.
    let r_t1 = query_files_with_store(store, q(Some("2"), None, None, None, None), &t1)
        .await
        .unwrap();
    assert_eq!(r_t1.total, 7);
    assert_eq!(r_t1.items.len(), 7);
    assert!(r_t1.items.iter().all(|f| f.tenant_id == 1));

    let r_t2 = query_files_with_store(store, q(None, None, None, None, None), &t2)
        .await
        .unwrap();
    assert_eq!(r_t2.total, 4);
    assert_eq!(r_t2.items.len(), 4);
    assert!(r_t2.items.iter().all(|f| f.tenant_id == 2));

    // 2. CrossTenant reads all, narrows via optional tenant_id, rejects invalid tenant_id.
    let r_all = query_files_with_store(store, q(None, None, None, None, None), &ct)
        .await
        .unwrap();
    assert_eq!(r_all.total, 11);
    assert_eq!(r_all.items.len(), 11);

    let r_narrow = query_files_with_store(store, q(Some("2"), None, None, None, None), &ct)
        .await
        .unwrap();
    assert_eq!(r_narrow.total, 4);
    assert_eq!(r_narrow.items.len(), 4);
    assert!(r_narrow.items.iter().all(|f| f.tenant_id == 2));

    for bad in ["abc", "-1", ""] {
        let err = query_files_with_store(store, q(Some(bad), None, None, None, None), &ct)
            .await
            .expect_err(&format!("invalid tenant_id `{bad}` must return error"));
        assert_eq!(err.code(), "FILE_QUERY_2005");
    }

    // 3. Direct Store call cannot bypass Single scope with a conflicting narrow_tenant_id.
    let conflict = store
        .query_files(
            &FileMetadataQuery {
                narrow_tenant_id: Some(2),
                user_id: None,
                filename_contains: None,
                limit: 20,
                offset: 0,
            },
            &t1,
        )
        .await
        .unwrap();
    assert_eq!(conflict.total, 0);
    assert!(conflict.items.is_empty());

    // 4. user_id, filename fuzzy, combined, empty-string, and no-match filters.
    let by_user = query_files_with_store(store, q(None, Some("u1"), None, None, None), &t1)
        .await
        .unwrap();
    assert_eq!((by_user.total, by_user.items.len()), (5, 5));
    assert!(by_user
        .items
        .iter()
        .all(|f| f.user_id.as_deref() == Some("u1") && f.tenant_id == 1));

    let by_fuzzy = query_files_with_store(store, q(None, None, Some("lph"), None, None), &t1)
        .await
        .unwrap();
    assert_eq!((by_fuzzy.total, by_fuzzy.items.len()), (5, 5));
    assert!(by_fuzzy.items.iter().all(|f| f.filename == "alpha.txt"));

    let combined = query_files_with_store(
        store,
        q(None, Some("u1"), Some("alpha.txt"), None, None),
        &t1,
    )
    .await
    .unwrap();
    assert_eq!((combined.total, combined.items.len()), (3, 3));

    let empty_filters = query_files_with_store(store, q(None, Some(""), Some(""), None, None), &t1)
        .await
        .unwrap();
    assert_eq!((empty_filters.total, empty_filters.items.len()), (7, 7));

    let no_match = query_files_with_store(
        store,
        q(None, None, Some("nonexistent.bin"), None, None),
        &t1,
    )
    .await
    .unwrap();
    assert_eq!((no_match.total, no_match.items.len()), (0, 0));

    // 5. Pagination boundaries, COUNT == list filter parity, DESC order, and u32::MAX offset safety.
    let p1 = query_files_with_store(store, q(None, None, None, Some(1), Some(4)), &t1)
        .await
        .unwrap();
    let p2 = query_files_with_store(store, q(None, None, None, Some(2), Some(4)), &t1)
        .await
        .unwrap();
    let p3 = query_files_with_store(store, q(None, None, None, Some(3), Some(4)), &t1)
        .await
        .unwrap();
    assert_eq!((p1.total, p1.items.len()), (7, 4));
    assert_eq!((p2.total, p2.items.len()), (7, 3));
    assert_eq!((p3.total, p3.items.len()), (7, 0));

    let mut ordered_ids = Vec::new();
    let mut ordered_ts = Vec::new();
    for item in p1.items.into_iter().chain(p2.items) {
        ordered_ids.push(item.id);
        ordered_ts.push(item.created_at);
    }
    assert_eq!(ordered_ids.len(), 7);
    assert_eq!(ordered_ids.iter().collect::<HashSet<_>>().len(), 7);
    for pair in ordered_ts.windows(2) {
        assert!(pair[0] > pair[1], "results must be ordered created_at DESC");
    }
    assert_eq!(ordered_ids[0], "c-t1-u2-a-7");
    assert_eq!(ordered_ids[6], "c-t1-u1-a-1");

    let zero_clamped = query_files_with_store(store, q(None, None, None, Some(0), Some(0)), &t1)
        .await
        .unwrap();
    assert_eq!(
        (
            zero_clamped.page,
            zero_clamped.size,
            zero_clamped.total,
            zero_clamped.items.len()
        ),
        (1, 1, 7, 1)
    );

    let max_page =
        query_files_with_store(store, q(None, None, None, Some(u32::MAX), Some(100)), &t1)
            .await
            .unwrap();
    assert_eq!(
        (max_page.page, max_page.size, max_page.total),
        (u32::MAX, 100, 7)
    );
    assert!(max_page.items.is_empty());

    // 6. get_file_info: own tenant ok, cross-tenant blocked, missing blocked, CrossTenant ok.
    let own = get_file_info_with_store(store, "c-t1-u1-a-1", &t1)
        .await
        .unwrap();
    assert_eq!(own.id, "c-t1-u1-a-1");
    assert_eq!(own.tenant_id, 1);
    assert_eq!(own.filename, "alpha.txt");

    let denied = get_file_info_with_store(store, "c-t1-u1-a-1", &t2)
        .await
        .expect_err("Single(2) must not read tenant 1 file");
    assert_eq!(denied.code(), "FILE_ITEM_1001");

    let missing = get_file_info_with_store(store, "does-not-exist", &t1)
        .await
        .expect_err("missing id must return FILE_ITEM_1001");
    assert_eq!(missing.code(), "FILE_ITEM_1001");

    let ct_t1 = get_file_info_with_store(store, "c-t1-u1-a-1", &ct)
        .await
        .unwrap();
    let ct_t2 = get_file_info_with_store(store, "c-t2-u1-a-1", &ct)
        .await
        .unwrap();
    assert_eq!(ct_t1.tenant_id, 1);
    assert_eq!(ct_t2.tenant_id, 2);
}

#[tokio::test]
async fn contract_inmemory_file_metadata_store() {
    let store = InMemoryFileMetadataStore::with_files(contract_dataset());
    assert_file_metadata_store_contract(&store).await;
}

#[tokio::test]
async fn contract_mysql_file_metadata_store() {
    let handle = common::spawn_mysql().await;
    for row in contract_dataset() {
        sqlx::query(
            r#"INSERT INTO file_files
               (id, filename, content_type, size, hash, storage_path, tenant_id, user_id, is_temporary, expires_at, created_at, updated_at)
               VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
        )
        .bind(&row.id)
        .bind(&row.filename)
        .bind(&row.content_type)
        .bind(row.size)
        .bind(&row.hash)
        .bind(&row.storage_path)
        .bind(row.tenant_id)
        .bind(&row.user_id)
        .bind(row.is_temporary)
        .bind(row.expires_at)
        .bind(row.created_at)
        .bind(row.updated_at)
        .execute(&handle.pool)
        .await
        .expect("seed contract file row into mysql");
    }

    let store = SqlFileMetadataStore::new(digua_common_db::DbPool::Mysql(handle.pool));
    assert_file_metadata_store_contract(&store).await;
}

/// Dedicated LIKE-wildcard dataset so the wildcard tests below assert
/// deliberate filenames instead of relying on coincidental hits in
/// `contract_dataset` (whose plain `alpha.txt` / `beta.txt` rows would
/// satisfy `%` queries trivially).
///
/// Expectations were verified empirically against real MySQL 8.0 and
/// PostgreSQL 16 with `SELECT '<filename>' LIKE '%<filter>%'` before being
/// encoded here.
fn like_dataset() -> Vec<FileInfo> {
    let mut rows = Vec::new();
    let mut push =
        |id: &str, minute: i64, tenant_id: i64, user_id: Option<&str>, filename: &str| {
            let ts = base_time() + Duration::minutes(minute);
            rows.push(FileInfo {
                id: id.to_string(),
                filename: filename.to_string(),
                content_type: Some("text/plain".to_string()),
                size: 100 + minute,
                hash: Some(format!("hash-{id}")),
                storage_path: format!("contract/{id}"),
                tenant_id,
                user_id: user_id.map(str::to_string),
                is_temporary: false,
                expires_at: None,
                created_at: ts,
                updated_at: ts,
                url: String::new(),
            });
        };

    // Tenant 1: wildcard-semantics filenames (minutes 1..=5).
    push("l-report-lit", 1, 1, Some("u1"), "report_2026.pdf");
    push("l-report-wc", 2, 1, Some("u1"), "reportA2026.pdf");
    push("l-report-none", 3, 1, Some("u1"), "report2026.pdf");
    push("l-alpha", 4, 1, Some("u1"), "alpha.txt");
    push("l-utf8", 5, 1, Some("u1"), "季度报告.pdf");
    // Tenant 2: proves Single(1) LIKE queries stay tenant-scoped.
    push("l-t2", 20, 2, Some("u2"), "other_tenant_alpha.txt");
    rows
}

/// Shared LIKE-wildcard contract asserting that `%` / `_` are treated as SQL
/// wildcards (not literal characters) and that COUNT == items under tenant
/// scope, on top of any `FileMetadataStore` implementation.
///
/// Filters deliberately avoid case-sensitive expectations: MySQL's default
/// `*_ai_ci` collations make LIKE case-insensitive while PostgreSQL and the
/// InMemory store are case-sensitive, so case behavior is NOT part of the
/// store contract (documented dialect gap).
async fn assert_like_wildcard_contract<S: FileMetadataStore + Sync>(store: &S) {
    let t1 = TenantScope::Single(1);
    let ct = TenantScope::CrossTenant;

    // 1. `%` is a wildcard matching every (non-NULL) filename, and tenant
    //    scope still applies: Single(1) sees 5 rows, CrossTenant sees all 6.
    let pct = query_files_with_store(store, q(None, None, Some("%"), None, None), &t1)
        .await
        .unwrap();
    assert_eq!(
        (pct.total, pct.items.len()),
        (5, 5),
        "`%` must match all tenant-1 rows"
    );
    assert!(pct.items.iter().all(|f| f.tenant_id == 1));
    assert!(
        !pct.items.iter().any(|f| f.id == "l-t2"),
        "Single(1) must not leak the tenant-2 row"
    );

    let pct_all = query_files_with_store(store, q(None, None, Some("%"), None, None), &ct)
        .await
        .unwrap();
    assert_eq!(pct_all.total, 6, "`%` under CrossTenant matches all 6 rows");
    assert!(pct_all.items.iter().any(|f| f.id == "l-t2"));

    // 2. `_` is a single-character wildcard: every seeded filename is
    //    non-empty, so all 5 tenant-1 rows match, same as `%` here.
    let under = query_files_with_store(store, q(None, None, Some("_"), None, None), &t1)
        .await
        .unwrap();
    assert_eq!(
        (under.total, under.items.len()),
        (5, 5),
        "`_` must match all non-empty names"
    );

    // 3. `report_2026` (one `_`): matches report_2026.pdf and
    //    reportA2026.pdf (the `_` spans `A`), but NOT report2026.pdf.
    let rep = query_files_with_store(store, q(None, None, Some("report_2026"), None, None), &t1)
        .await
        .unwrap();
    assert_eq!((rep.total, rep.items.len()), (2, 2));
    let ids: HashSet<_> = rep.items.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, HashSet::from(["l-report-lit", "l-report-wc"]));

    // 4. Combined literal + wildcard filter `p_f` (p + one char + f):
    //    matches the three report*.pdf rows via their `.pdf` tail and
    //    季度报告.pdf via `.pdf`, but not alpha.txt (no `f` at all).
    let combined = query_files_with_store(store, q(None, None, Some("p_f"), None, None), &t1)
        .await
        .unwrap();
    assert_eq!((combined.total, combined.items.len()), (4, 4));
    assert!(!combined.items.iter().any(|f| f.id == "l-alpha"));

    // 5. UTF-8 filter with `_`: `报_` matches 季度报告.pdf via `报告`.
    let utf8 = query_files_with_store(store, q(None, None, Some("报_"), None, None), &t1)
        .await
        .unwrap();
    assert_eq!((utf8.total, utf8.items.len()), (1, 1));
    assert_eq!(utf8.items[0].id, "l-utf8");
}

#[tokio::test]
async fn contract_inmemory_like_wildcards() {
    let store = InMemoryFileMetadataStore::with_files(like_dataset());
    assert_like_wildcard_contract(&store).await;
}

#[tokio::test]
async fn contract_mysql_like_wildcards() {
    let handle = common::spawn_mysql().await;
    for row in like_dataset() {
        sqlx::query(
            r#"INSERT INTO file_files
               (id, filename, content_type, size, hash, storage_path, tenant_id, user_id, is_temporary, expires_at, created_at, updated_at)
               VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
        )
        .bind(&row.id)
        .bind(&row.filename)
        .bind(&row.content_type)
        .bind(row.size)
        .bind(&row.hash)
        .bind(&row.storage_path)
        .bind(row.tenant_id)
        .bind(&row.user_id)
        .bind(row.is_temporary)
        .bind(row.expires_at)
        .bind(row.created_at)
        .bind(row.updated_at)
        .execute(&handle.pool)
        .await
        .expect("seed like contract file row into mysql");
    }

    let store = SqlFileMetadataStore::new(digua_common_db::DbPool::Mysql(handle.pool));
    assert_like_wildcard_contract(&store).await;
}

// ---------------------------------------------------------------------------
// Write-path contract (WP-1C-S2)
// ---------------------------------------------------------------------------

fn write_contract_file(
    id: &str,
    tenant_id: i64,
    temporary: bool,
    expires_in_secs: i64,
) -> FileInfo {
    let ts = base_time();
    FileInfo {
        id: id.to_string(),
        filename: format!("{id}.txt"),
        content_type: Some("text/plain".to_string()),
        size: 42,
        hash: Some(format!("hash-{id}")),
        storage_path: format!("contract/{id}"),
        tenant_id,
        user_id: Some("u-write".to_string()),
        is_temporary: temporary,
        expires_at: temporary.then(|| ts + Duration::seconds(expires_in_secs)),
        created_at: ts,
        updated_at: ts,
        url: String::new(),
    }
}

fn write_contract_presign(id: &str, file_id: &str, expires_in_secs: i64) -> PresignUrl {
    PresignUrl {
        id: id.to_string(),
        file_id: file_id.to_string(),
        operation: "get".to_string(),
        url: format!("https://presign/{id}"),
        expires_at: base_time() + Duration::seconds(expires_in_secs),
        created_by: None,
        created_at: base_time(),
    }
}

async fn assert_file_write_store_contract<S: FileMetadataStore + Sync>(store: &S) {
    let t1 = TenantScope::Single(1);
    let t2 = TenantScope::Single(2);

    // 1. save -> get round-trip preserves every column (incl. hash and
    //    temporary expiry).
    let f = write_contract_file("c-w-persist-1", 1, true, 3600);
    store.save_file_info(&f).await.unwrap();
    let got = store
        .get_file_info("c-w-persist-1", &t1)
        .await
        .unwrap()
        .expect("saved row must be readable in scope");
    assert_eq!(got.hash.as_deref(), Some("hash-c-w-persist-1"));
    assert_eq!(got.filename, "c-w-persist-1.txt");
    assert_eq!(got.size, 42);
    assert_eq!(got.storage_path, "contract/c-w-persist-1");
    assert_eq!(got.user_id.as_deref(), Some("u-write"));
    assert!(got.is_temporary);
    assert_eq!(got.expires_at, f.expires_at);
    assert_eq!(got.created_at, f.created_at);
    assert_eq!(got.updated_at, f.updated_at);

    // 2. delete_file_info is scope-guarded: other tenant cannot remove it.
    assert!(
        !store.delete_file_info("c-w-persist-1", &t2).await.unwrap(),
        "out-of-scope delete must report no row removed"
    );
    assert!(store
        .get_file_info("c-w-persist-1", &t1)
        .await
        .unwrap()
        .is_some());

    // 3. delete terminal state: in-scope delete -> true -> gone -> repeat false.
    assert!(store.delete_file_info("c-w-persist-1", &t1).await.unwrap());
    assert!(store
        .get_file_info("c-w-persist-1", &t1)
        .await
        .unwrap()
        .is_none());
    assert!(!store.delete_file_info("c-w-persist-1", &t1).await.unwrap());

    // 4. bare-id delete (cleanup path) spans tenants by design.
    let f2 = write_contract_file("c-w-bare-2", 2, false, 0);
    store.save_file_info(&f2).await.unwrap();
    assert!(
        !store.delete_file_info("c-w-bare-2", &t1).await.unwrap(),
        "Single(1) must not touch tenant 2 row"
    );
    assert!(store
        .delete_file_metadata_by_id("c-w-bare-2")
        .await
        .unwrap());
    assert!(!store
        .delete_file_metadata_by_id("c-w-bare-2")
        .await
        .unwrap());

    // 5. presign lifecycle: save -> per-file purge (idempotent).
    // file_presign_urls.file_id has a real FK to file_files.id, so the parent
    // rows must exist first (the InMemory backend enforces no FK — documented
    // non-equivalence, the SQL arm is the truthful one here).
    store
        .save_file_info(&write_contract_file("c-w-f1", 1, false, 0))
        .await
        .unwrap();
    store
        .save_file_info(&write_contract_file("c-w-f2", 1, false, 0))
        .await
        .unwrap();
    store
        .save_presign_url(&write_contract_presign("c-w-p1", "c-w-f1", 3600))
        .await
        .unwrap();
    store
        .save_presign_url(&write_contract_presign("c-w-p2", "c-w-f1", 60))
        .await
        .unwrap();
    store
        .save_presign_url(&write_contract_presign("c-w-p3", "c-w-f2", 3600))
        .await
        .unwrap();
    assert_eq!(
        store.delete_presign_urls_for_file("c-w-f1").await.unwrap(),
        2
    );
    assert_eq!(
        store.delete_presign_urls_for_file("c-w-f1").await.unwrap(),
        0,
        "per-file presign purge is idempotent"
    );

    // 6. expired presign purge: boundary is expires_at <= now.
    store
        .save_presign_url(&write_contract_presign("c-w-expired", "c-w-f2", 0))
        .await
        .unwrap();
    let now = base_time() + Duration::seconds(0); // == created/expires base for the expired row
    assert_eq!(store.delete_expired_presign_urls(now).await.unwrap(), 1);
    assert_eq!(
        store.delete_expired_presign_urls(now).await.unwrap(),
        0,
        "expired presign purge is idempotent"
    );
    assert_eq!(
        store.delete_presign_urls_for_file("c-w-f2").await.unwrap(),
        1,
        "unexpired presign row must survive the expired purge"
    );
    store.delete_presign_urls_for_file("c-w-f2").await.unwrap();
    // parents last (FK)
    assert!(store.delete_file_metadata_by_id("c-w-f1").await.unwrap());
    assert!(store.delete_file_metadata_by_id("c-w-f2").await.unwrap());

    // 7. find_expired_temporary_files: predicate (is_temporary AND
    //    expires_at <= now), expires_at ASC ordering, and limit.
    let past = write_contract_file("c-w-exp-1", 1, true, -7200);
    let past2 = write_contract_file("c-w-exp-2", 1, true, -3600);
    let future = write_contract_file("c-w-future", 1, true, 86400);
    let permanent = write_contract_file("c-w-perm", 1, false, 0);
    for f in [&past, &past2, &future, &permanent] {
        store.save_file_info(f).await.unwrap();
    }
    let now = base_time();
    let expired = store.find_expired_temporary_files(now, 10).await.unwrap();
    let ids: Vec<&str> = expired.iter().map(|f| f.id.as_str()).collect();
    assert!(ids.contains(&"c-w-exp-1") && ids.contains(&"c-w-exp-2"));
    assert!(
        !ids.contains(&"c-w-future") && !ids.contains(&"c-w-perm"),
        "unexpired / permanent rows must not be enumerated"
    );
    // LIMIT clamp: only the earliest-expiring row.
    let limited = store.find_expired_temporary_files(now, 1).await.unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].id, "c-w-exp-1"); // expires first (earliest expires_at ASC)
                                            // cleanup: remove rows so sibling suites stay isolated.
    for id in ["c-w-exp-1", "c-w-exp-2", "c-w-future", "c-w-perm"] {
        store.delete_file_metadata_by_id(id).await.unwrap();
    }
}

#[tokio::test]
async fn contract_inmemory_file_write_store() {
    let store = InMemoryFileMetadataStore::new();
    assert_file_write_store_contract(&store).await;
}

#[tokio::test]
async fn contract_mysql_file_write_store() {
    let handle = common::spawn_mysql().await;
    let store = SqlFileMetadataStore::new(digua_common_db::DbPool::Mysql(handle.pool));
    assert_file_write_store_contract(&store).await;
}
