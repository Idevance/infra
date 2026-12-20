//! WP-1C-02 L2 business logic tests for `file-service` metadata read paths
//! backed by `InMemoryFileMetadataStore` (zero database, zero HTTP, zero sleep).

use chrono::{DateTime, Duration, TimeZone, Utc};
use file_service::models::file_info::{FileInfo, QueryFiles};
use file_service::services::file::{get_file_info_with_store, query_files_with_store};
use file_service::store::in_memory::InMemoryFileMetadataStore;
use file_service::store::{FileMetadataQuery, FileMetadataStore};
use idevance_common_error::ErrorKind;
use idevance_jwt_ctx::TenantScope;
use std::collections::HashSet;

fn base_time() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0)
        .single()
        .expect("valid base timestamp")
}

fn make_file(
    id: &str,
    minute_offset: i64,
    tenant_id: i64,
    user_id: Option<&str>,
    filename: &str,
) -> FileInfo {
    let ts = base_time() + Duration::minutes(minute_offset);
    FileInfo {
        id: id.to_string(),
        filename: filename.to_string(),
        content_type: Some("text/plain".to_string()),
        size: 128,
        hash: Some("deadbeef".to_string()),
        storage_path: format!("seed/{id}"),
        tenant_id,
        user_id: user_id.map(str::to_string),
        is_temporary: false,
        expires_at: None,
        created_at: ts,
        updated_at: ts,
        url: String::new(),
    }
}

/// Seed dataset mirroring `query_files_test.rs`:
/// - tenant 1: u1×3 alpha.txt (m=1..=3), u1×2 beta.txt (m=4..=5), u2×2 alpha.txt (m=6..=7) -> 7 rows
/// - tenant 2: u1×4 alpha.txt (m=1..=4) -> 4 rows
fn seeded_store() -> InMemoryFileMetadataStore {
    let mut files = Vec::new();
    for n in 1..=3 {
        files.push(make_file(
            &format!("t1-u1-a-{n}"),
            n,
            1,
            Some("u1"),
            "alpha.txt",
        ));
    }
    for n in 4..=5 {
        files.push(make_file(
            &format!("t1-u1-b-{n}"),
            n,
            1,
            Some("u1"),
            "beta.txt",
        ));
    }
    for n in 6..=7 {
        files.push(make_file(
            &format!("t1-u2-a-{n}"),
            n,
            1,
            Some("u2"),
            "alpha.txt",
        ));
    }
    for n in 1..=4 {
        files.push(make_file(
            &format!("t2-u1-a-{n}"),
            n,
            2,
            Some("u1"),
            "alpha.txt",
        ));
    }
    InMemoryFileMetadataStore::with_files(files)
}

fn query_with(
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

#[tokio::test]
async fn single_scope_isolates_tenant_and_ignores_client_tenant_id() {
    let store = seeded_store();

    let res = query_files_with_store(
        &store,
        query_with(Some("2"), None, None, None, None),
        &TenantScope::Single(1),
    )
    .await
    .expect("single scope query");
    assert_eq!(res.total, 7);
    assert_eq!(res.items.len(), 7);
    assert!(res.items.iter().all(|f| f.tenant_id == 1));

    let t2 = query_files_with_store(
        &store,
        query_with(None, None, None, None, None),
        &TenantScope::Single(2),
    )
    .await
    .expect("tenant 2 query");
    assert_eq!(t2.total, 4);
    assert_eq!(t2.items.len(), 4);
    assert!(t2.items.iter().all(|f| f.tenant_id == 2));
}

#[tokio::test]
async fn cross_tenant_reads_all_narrows_and_rejects_invalid_tenant_id() {
    let store = seeded_store();

    // Unfiltered CrossTenant sees all 11 rows across tenants.
    let all = query_files_with_store(
        &store,
        query_with(None, None, None, None, None),
        &TenantScope::CrossTenant,
    )
    .await
    .expect("cross tenant all");
    assert_eq!(all.total, 11);
    assert_eq!(all.items.len(), 11);

    // Optional tenant_id narrows CrossTenant result to tenant 2.
    let narrowed = query_files_with_store(
        &store,
        query_with(Some("2"), None, None, None, None),
        &TenantScope::CrossTenant,
    )
    .await
    .expect("cross tenant narrow");
    assert_eq!(narrowed.total, 4);
    assert_eq!(narrowed.items.len(), 4);
    assert!(narrowed.items.iter().all(|f| f.tenant_id == 2));

    // Invalid tenant_id values return FILE_QUERY_2005 (fail-closed).
    for invalid in ["abc", "-1", ""] {
        let err = query_files_with_store(
            &store,
            query_with(Some(invalid), None, None, None, None),
            &TenantScope::CrossTenant,
        )
        .await
        .expect_err(&format!("invalid tenant_id `{invalid}` must error"));
        assert_eq!(err.code(), "FILE_QUERY_2005");
        assert_eq!(err.kind(), ErrorKind::BadRequest);
    }
}

#[tokio::test]
async fn direct_store_call_cannot_bypass_single_scope_with_narrow_tenant_id() {
    let store = seeded_store();

    // Even if a caller bypasses normalize_file_query and passes conflicting
    // Single(1) + narrow_tenant_id=Some(2), the store applies both as AND and
    // fails closed with zero rows.
    let filter = FileMetadataQuery {
        narrow_tenant_id: Some(2),
        user_id: None,
        filename_contains: None,
        limit: 20,
        offset: 0,
    };
    let page = store
        .query_files(&filter, &TenantScope::Single(1))
        .await
        .expect("store query should succeed with empty intersection");
    assert_eq!(page.total, 0);
    assert!(page.items.is_empty());
}

#[tokio::test]
async fn filters_by_user_id_filename_and_combined() {
    let store = seeded_store();
    // Add a row with NULL user_id and UTF-8 filename to check both edge cases.
    store.insert(make_file("t1-anon", 8, 1, None, "季度报告.pdf"));
    let scope = TenantScope::Single(1);

    // user_id only (excludes NULL user_id and u2)
    let by_user = query_files_with_store(
        &store,
        query_with(None, Some("u1"), None, None, None),
        &scope,
    )
    .await
    .unwrap();
    assert_eq!(by_user.total, 5);
    assert!(by_user
        .items
        .iter()
        .all(|f| f.user_id.as_deref() == Some("u1") && f.tenant_id == 1));

    // filename fuzzy substring match
    let by_name = query_files_with_store(
        &store,
        query_with(None, None, Some("lph"), None, None),
        &scope,
    )
    .await
    .unwrap();
    assert_eq!(by_name.total, 5);
    assert!(by_name.items.iter().all(|f| f.filename == "alpha.txt"));

    // UTF-8 filename substring match
    let by_utf8 = query_files_with_store(
        &store,
        query_with(None, None, Some("报告"), None, None),
        &scope,
    )
    .await
    .unwrap();
    assert_eq!(by_utf8.total, 1);
    assert_eq!(by_utf8.items[0].id, "t1-anon");

    // Combined user_id + filename
    let combined = query_files_with_store(
        &store,
        query_with(None, Some("u1"), Some("alpha.txt"), None, None),
        &scope,
    )
    .await
    .unwrap();
    assert_eq!(combined.total, 3);
    assert!(combined
        .items
        .iter()
        .all(|f| f.user_id.as_deref() == Some("u1") && f.filename == "alpha.txt"));

    // No match -> empty items and total=0
    let empty = query_files_with_store(
        &store,
        query_with(None, None, Some("nonexistent.bin"), None, None),
        &scope,
    )
    .await
    .unwrap();
    assert_eq!(empty.total, 0);
    assert!(empty.items.is_empty());
}

#[tokio::test]
async fn empty_string_user_and_filename_filters_are_ignored() {
    let store = seeded_store();
    let scope = TenantScope::Single(1);

    let res = query_files_with_store(
        &store,
        query_with(None, Some(""), Some(""), None, None),
        &scope,
    )
    .await
    .unwrap();
    assert_eq!(res.total, 7);
    assert_eq!(res.items.len(), 7);
}

#[tokio::test]
async fn pagination_count_consistency_ordering_and_overflow_protection() {
    let store = seeded_store();
    let scope = TenantScope::Single(1);

    // page 1/2/3 with size=4 -> 4, 3, 0 items; total always 7.
    let p1 = query_files_with_store(
        &store,
        query_with(None, None, None, Some(1), Some(4)),
        &scope,
    )
    .await
    .unwrap();
    let p2 = query_files_with_store(
        &store,
        query_with(None, None, None, Some(2), Some(4)),
        &scope,
    )
    .await
    .unwrap();
    let p3 = query_files_with_store(
        &store,
        query_with(None, None, None, Some(3), Some(4)),
        &scope,
    )
    .await
    .unwrap();

    assert_eq!((p1.total, p1.items.len(), p1.page, p1.size), (7, 4, 1, 4));
    assert_eq!((p2.total, p2.items.len(), p2.page, p2.size), (7, 3, 2, 4));
    assert_eq!((p3.total, p3.items.len(), p3.page, p3.size), (7, 0, 3, 4));

    // Verify strictly descending created_at order and zero overlap/gaps across pages.
    let mut all: Vec<FileInfo> = Vec::new();
    all.extend(p1.items);
    all.extend(p2.items);
    assert_eq!(all.len(), 7);
    for pair in all.windows(2) {
        assert!(
            pair[0].created_at > pair[1].created_at,
            "items must be ordered by created_at DESC"
        );
    }
    let unique_ids: HashSet<_> = all.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(unique_ids.len(), 7);

    // Boundary clamps: page=0, size=0 -> (1, 1); size=500 -> 100.
    let clamped = query_files_with_store(
        &store,
        query_with(None, None, None, Some(0), Some(0)),
        &scope,
    )
    .await
    .unwrap();
    assert_eq!(
        (
            clamped.page,
            clamped.size,
            clamped.total,
            clamped.items.len()
        ),
        (1, 1, 7, 1)
    );
    assert_eq!(clamped.items[0].id, "t1-u2-a-7", "newest row first");

    // Wide-integer offset overflow protection: page=u32::MAX, size=100 -> empty page, no wrap.
    let max_page = query_files_with_store(
        &store,
        query_with(None, None, None, Some(u32::MAX), Some(100)),
        &scope,
    )
    .await
    .unwrap();
    assert_eq!(
        (max_page.page, max_page.size, max_page.total),
        (u32::MAX, 100, 7)
    );
    assert!(max_page.items.is_empty());
}

#[tokio::test]
async fn get_file_info_enforces_tenant_scope_and_not_found_code() {
    let store = seeded_store();

    // Own tenant reads successfully.
    let info = get_file_info_with_store(&store, "t1-u1-a-1", &TenantScope::Single(1))
        .await
        .expect("own tenant must read");
    assert_eq!(info.id, "t1-u1-a-1");
    assert_eq!(info.tenant_id, 1);
    assert_eq!(info.filename, "alpha.txt");

    // Other tenant gets FILE_ITEM_1001 (not found).
    let cross_err = get_file_info_with_store(&store, "t1-u1-a-1", &TenantScope::Single(2))
        .await
        .expect_err("other tenant must not see file");
    assert_eq!(cross_err.code(), "FILE_ITEM_1001");
    assert_eq!(cross_err.kind(), ErrorKind::NotFound);

    // Nonexistent id gets FILE_ITEM_1001.
    let missing = get_file_info_with_store(&store, "no-such-id", &TenantScope::Single(1))
        .await
        .expect_err("missing id must return not found");
    assert_eq!(missing.code(), "FILE_ITEM_1001");

    // CrossTenant reads any tenant's file.
    let t1_via_ct = get_file_info_with_store(&store, "t1-u1-a-1", &TenantScope::CrossTenant)
        .await
        .expect("CrossTenant reads t1");
    let t2_via_ct = get_file_info_with_store(&store, "t2-u1-a-1", &TenantScope::CrossTenant)
        .await
        .expect("CrossTenant reads t2");
    assert_eq!(t1_via_ct.tenant_id, 1);
    assert_eq!(t2_via_ct.tenant_id, 2);
}

#[tokio::test]
async fn backend_error_maps_to_sanitized_internal_db_error() {
    let store = seeded_store();
    let secret = "mysql://root:top-secret@db.internal/superpowers";
    store.set_error(Some(format!("simulated backend failure: {secret}")));

    let err = query_files_with_store(
        &store,
        query_with(None, None, None, None, None),
        &TenantScope::Single(1),
    )
    .await
    .expect_err("injected backend error must propagate");
    assert_eq!(err.code(), "DB_ERR");
    assert_eq!(err.kind(), ErrorKind::Internal);

    let err_get = get_file_info_with_store(&store, "t1-u1-a-1", &TenantScope::Single(1))
        .await
        .expect_err("injected backend error must propagate on get_file_info");
    assert_eq!(err_get.code(), "DB_ERR");
    assert_eq!(err_get.kind(), ErrorKind::Internal);
}

/// (filename, filter, matches) triplets probing the SQL LIKE wildcard
/// semantics that `InMemoryFileMetadataStore` must mirror for the
/// production predicate `filename LIKE '%{filter}%'`.
///
/// Expectations below were verified empirically against real MySQL 8.0 and
/// PostgreSQL 16 (`SELECT '<filename>' LIKE '%<filter>%'`), NOT invented.
///
/// Note on `(alpha.txt, a_t)`: it matches, because `alpha.txt` contains the
/// substring `a.t` (`a` + any char + `t`); SQL `_` is a single-character
/// wildcard, not a literal underscore. It is kept here as a deliberate
/// regression guard against reintroducing literal-substring `str::contains`
/// semantics.
const LIKE_CASES: &[(&str, &str, bool)] = &[
    // Literal substring (no wildcards in filter).
    ("report_2026.pdf", "report_2026", true),
    // `_` as a single-character wildcard.
    ("reportA2026.pdf", "report_2026", true),
    // `_` requires exactly one character between "report" and "2026".
    ("report2026.pdf", "report_2026", false),
    // `%` matches everything (non-NULL), including the empty remainder.
    ("alpha.txt", "%", true),
    ("alpha.txt", "a%", true),
    ("alpha.txt", "%txt", true),
    ("alpha.txt", "a%txt", true),
    // Consecutive `%` collapse to a single `%`.
    ("alpha.txt", "a%%txt", true),
    // `a_t` = a + exactly one char + t: "a.t" inside alpha.txt matches.
    ("alpha.txt", "a_t", true),
    // `_` cannot span the end of the string.
    ("alpha.txt", "xt_", false),
    // UTF-8: `_`/`%` operate on characters, not bytes.
    ("季度报告.pdf", "报_", true),
    ("季度报告.pdf", "报%%", true),
    // `_` after 告 eats the `.`, then the literal `.` would need `p`.
    ("季度报告.pdf", "告_.", false),
];

#[tokio::test]
async fn sql_like_wildcard_semantics_matches_production_sql() {
    for (filename, filter, expected) in LIKE_CASES {
        let store =
            InMemoryFileMetadataStore::with_files([make_file("f", 1, 1, Some("u"), filename)]);
        let page = query_files_with_store(
            &store,
            query_with(None, None, Some(filter), None, None),
            &TenantScope::Single(1),
        )
        .await
        .unwrap_or_else(|e| panic!("query with filter `{filter}` must not error: {e}"));
        assert_eq!(
            page.total as usize,
            usize::from(*expected),
            "filename `{filename}` vs filter `{filter}`: expected match={expected}"
        );
        assert_eq!(page.items.len(), page.total as usize, "COUNT == items");
    }
}

#[tokio::test]
async fn sql_like_case_sensitivity_documented_gap() {
    // InMemory is case-sensitive. This matches PostgreSQL LIKE but NOT
    // MySQL's default *_ai_ci collations (where LIKE is case-insensitive) —
    // InMemory case behavior therefore does not represent production
    // collations; see the dialect-gap notes on `sql_like_contains` and the
    // contract test file. This test only pins the InMemory behavior itself.
    let store =
        InMemoryFileMetadataStore::with_files([make_file("f", 1, 1, Some("u"), "alpha.txt")]);
    let upper = query_files_with_store(
        &store,
        query_with(None, None, Some("ALPHA"), None, None),
        &TenantScope::Single(1),
    )
    .await
    .unwrap();
    assert_eq!(
        upper.total, 0,
        "case-sensitive: ALPHA must not match alpha.txt"
    );

    let exact = query_files_with_store(
        &store,
        query_with(None, None, Some("alpha"), None, None),
        &TenantScope::Single(1),
    )
    .await
    .unwrap();
    assert_eq!(exact.total, 1);
}
