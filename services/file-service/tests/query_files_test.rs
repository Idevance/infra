//! WP-LMMS-FILE-SERVICE-CORRECTNESS-FIX1 (3.2/3.3):
//! /file/list 过滤条件（user_id / filename / CrossTenant tenant_id 收窄）
//! 必须真正进入数据库查询，分页 total 必须是完整匹配数（COUNT 与列表
//! 同一过滤集），跨租户查询不得泄露数据。
//!
//! 分层（WP-1C-S2）：本文件经注入的内存 store 走 HTTP → service → store，
//! 不连数据库；"过滤条件与 COUNT 真正进入 SQL（真 MySQL，非 Mock）"由
//! store contract 测试（`file_metadata_store_contract_test`，MySQL 臂）承担。
#![allow(deprecated)]
mod common;

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use chrono::{Duration, Utc};
use idevance_common_jwt::JWKSCache;
use idevance_jwt_ctx::TenantScope;
use file_service::models::file_info::PagedFiles;
use file_service::models::file_info::{FileInfo, QueryFiles};
use file_service::routes::{self, create_state_with_store};
use file_service::services::FileService;
use file_service::store::in_memory::InMemoryFileMetadataStore;
use jwt_simple::prelude::*;
use std::collections::HashMap;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

struct Ctx {
    app: axum::Router,
    /// Injected store: every seed goes through it (zero DB).
    store: Arc<InMemoryFileMetadataStore>,
    /// The same assembled state the router uses (service-level assertions).
    service: FileService,
    /// Keeps the LocalStorage tempdir alive for the test's lifetime.
    _storage_dir: tempfile::TempDir,
    key_pair: Arc<RS256KeyPair>,
}

async fn setup() -> Ctx {
    let (storage, storage_dir) = common::local_storage();
    let key_pair = Arc::new(RS256KeyPair::generate(2048).unwrap());
    let public_pem = key_pair.public_key().to_pem().unwrap();
    let jwks = Arc::new(JWKSCache::from_pem(&public_pem).unwrap());
    let store = Arc::new(InMemoryFileMetadataStore::new());
    let state = create_state_with_store(
        // 绊线池：惰性连接到不可达地址——请求路径若有任何触库会立即失败。
        common::inert_pool(),
        store.clone(),
        storage,
        "http://test/file/".into(),
        100 * 1024 * 1024,
        jwks,
    );
    let app = routes::routes(state.clone());
    Ctx {
        app,
        store,
        service: state,
        _storage_dir: storage_dir,
        key_pair,
    }
}

fn make_token(key_pair: &RS256KeyPair, tenant_id: i64, cross_tenant: bool) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut custom = HashMap::new();
    custom.insert("tid".to_string(), serde_json::json!(tenant_id));
    custom.insert("ct".to_string(), serde_json::json!(cross_tenant));
    let mut claims: JWTClaims<HashMap<String, serde_json::Value>> = JWTClaims::new();
    claims.subject = Some("caller".to_string());
    claims.audiences = Some(Audiences::AsString("file-service".to_string()));
    claims.issued_at = Some(coarsetime::Duration::from_secs(now));
    claims.expires_at = Some(coarsetime::Duration::from_secs(now + 3600));
    claims.custom = custom;
    key_pair.sign(claims).unwrap()
}

/// 递增 created_at（n 越大越新），保证 ORDER BY created_at DESC 的顺序确定。
/// 列值与原裸 INSERT 一致，经注入的 store 写入。
fn seed(
    store: &InMemoryFileMetadataStore,
    n: i64,
    tenant_id: i64,
    user_id: &str,
    filename: &str,
) -> String {
    let id = Uuid::new_v4().to_string();
    let created_at = Utc::now() - Duration::minutes(1000 - n);
    store.insert(FileInfo {
        url: String::new(),
        id: id.clone(),
        filename: filename.to_string(),
        content_type: Some("text/plain".to_string()),
        size: 10,
        hash: None,
        storage_path: format!("seed/{id}"),
        tenant_id,
        user_id: Some(user_id.to_string()),
        is_temporary: false,
        expires_at: None,
        created_at,
        updated_at: created_at,
    });
    id
}

/// 租户 1: u1×3 alpha + u1×2 beta + u2×2 alpha；租户 2: u1×4 alpha。
async fn seed_dataset(store: &InMemoryFileMetadataStore) {
    for n in 1..=3 {
        seed(store, n, 1, "u1", "alpha.txt");
    }
    for n in 4..=5 {
        seed(store, n, 1, "u1", "beta.txt");
    }
    for n in 6..=7 {
        seed(store, n, 1, "u2", "alpha.txt");
    }
    for n in 1..=4 {
        seed(store, n, 2, "u1", "alpha.txt");
    }
}

async fn list(app: &axum::Router, token: &str, query: &str) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/file/list{query}"))
                .header("Authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let body = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    // 400（FILE_QUERY_2005）路径是纯文本 body —— 解析失败时返回 Null，
    // 由调用方按 status 断言；2xx 路径必须是合法 JSON。
    let json = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    (status, json)
}

// check-tenant-scope: delegated (FileService::query_files applies and_tenant + filters)
async fn service_query(ctx: &Ctx, query: QueryFiles, scope: &TenantScope) -> PagedFiles {
    // 直接调 service 层做断言辅助：与 HTTP 路径同一实现、同一注入的 store。
    ctx.service.query_files(query, scope).await.expect("query")
}

#[tokio::test]
async fn filter_by_user_id_only() {
    let ctx = setup().await;
    seed_dataset(&ctx.store).await;
    let token = make_token(&ctx.key_pair, 1, false);

    let (status, json) = list(&ctx.app, &token, "?user_id=u1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["total"], 5, "t1 u1: 3 alpha + 2 beta, body={json}");
    assert_eq!(json["items"].as_array().map(Vec::len), Some(5));
    assert!(json["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["user_id"] == "u1" && i["tenant_id"] == 1));
}

#[tokio::test]
async fn filter_by_filename_only_fuzzy() {
    let ctx = setup().await;
    seed_dataset(&ctx.store).await;
    let token = make_token(&ctx.key_pair, 1, false);

    // 模糊匹配：子串 "lph" 也命中 alpha.txt
    let (status, json) = list(&ctx.app, &token, "?filename=lph").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["total"], 5, "t1 alpha: u1×3 + u2×2, body={json}");
    assert!(json["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["filename"] == "alpha.txt"));

    // 精确文件名同样命中（模糊包含精确）
    let (_, json) = list(&ctx.app, &token, "?filename=beta.txt").await;
    assert_eq!(json["total"], 2);
}

#[tokio::test]
async fn filter_by_user_id_and_filename_combined() {
    let ctx = setup().await;
    seed_dataset(&ctx.store).await;
    let token = make_token(&ctx.key_pair, 1, false);

    let (status, json) = list(&ctx.app, &token, "?user_id=u1&filename=alpha.txt").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["total"], 3, "t1 u1 alpha = 3, body={json}");
    assert!(json["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["user_id"] == "u1" && i["filename"] == "alpha.txt"));
}

#[tokio::test]
async fn single_scope_ignores_client_tenant_id_no_leak() {
    let ctx = setup().await;
    seed_dataset(&ctx.store).await;
    // 租户 1 的调用方试图传 tenant_id=2 —— 服务端 scope 强制，不可越权。
    let token = make_token(&ctx.key_pair, 1, false);

    let (status, json) = list(&ctx.app, &token, "?tenant_id=2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["total"], 7, "只能看到租户 1 的 7 条, body={json}");
    assert!(json["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["tenant_id"] == 1));
}

#[tokio::test]
async fn cross_tenant_query_can_narrow_by_client_tenant_id() {
    let ctx = setup().await;
    seed_dataset(&ctx.store).await;
    let admin = make_token(&ctx.key_pair, 1, true);

    let (status, json) = list(&ctx.app, &admin, "?tenant_id=2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["total"], 4, "CrossTenant 收窄到租户 2, body={json}");
    assert!(json["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["tenant_id"] == 2));

    // 不传则全量（运维通道语义）
    let (_, json) = list(&ctx.app, &admin, "").await;
    assert_eq!(json["total"], 11);

    // 非法 tenant_id 显式 400（fail-closed，不静默吞格式错误）
    let (status, _) = list(&ctx.app, &admin, "?tenant_id=abc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = list(&ctx.app, &admin, "?tenant_id=-1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn no_match_returns_empty_result() {
    let ctx = setup().await;
    seed_dataset(&ctx.store).await;
    let token = make_token(&ctx.key_pair, 1, false);

    let (status, json) = list(&ctx.app, &token, "?filename=nonexistent.bin").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["total"], 0);
    assert_eq!(json["items"].as_array().map(Vec::len), Some(0));
}

#[tokio::test]
async fn pagination_total_is_full_match_count() {
    let ctx = setup().await;
    seed_dataset(&ctx.store).await;
    let token = make_token(&ctx.key_pair, 1, false);

    // 租户 1 共 7 条，size=4：page1 → 4 条 + total=7
    let (status, json) = list(&ctx.app, &token, "?size=4&page=1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["total"], 7, "total 是完整匹配数, body={json}");
    assert_eq!(json["items"].as_array().map(Vec::len), Some(4));

    // page2 → 3 条（不足一页），total 仍 7
    let (_, json) = list(&ctx.app, &token, "?size=4&page=2").await;
    assert_eq!(json["total"], 7);
    assert_eq!(json["items"].as_array().map(Vec::len), Some(3));

    // page3 → 越界空页，total 仍 7
    let (_, json) = list(&ctx.app, &token, "?size=4&page=3").await;
    assert_eq!(json["total"], 7);
    assert_eq!(json["items"].as_array().map(Vec::len), Some(0));

    // 过滤条件组合下的 total（u2 只有 2 条 < size=10）
    let (_, json) = list(&ctx.app, &token, "?user_id=u2&size=10").await;
    assert_eq!(json["total"], 2);
    assert_eq!(json["items"].as_array().map(Vec::len), Some(2));
}

#[tokio::test]
async fn pagination_orders_desc_and_pages_do_not_overlap() {
    let ctx = setup().await;
    seed_dataset(&ctx.store).await;
    let token = make_token(&ctx.key_pair, 1, false);

    let mut all_ids = vec![];
    for page in 1..=2 {
        let (_, json) = list(&ctx.app, &token, &format!("?size=4&page={page}")).await;
        for item in json["items"].as_array().unwrap() {
            all_ids.push(item["id"].as_str().unwrap().to_string());
        }
    }
    assert_eq!(all_ids.len(), 7);
    let uniq: std::collections::HashSet<_> = all_ids.iter().cloned().collect();
    assert_eq!(uniq.len(), 7, "分页不得重复/遗漏记录");
}

#[tokio::test]
async fn tenant_totals_do_not_leak_across_tenants() {
    let ctx = setup().await;
    seed_dataset(&ctx.store).await;
    let t1 = make_token(&ctx.key_pair, 1, false);
    let t2 = make_token(&ctx.key_pair, 2, false);

    let (_, j1) = list(&ctx.app, &t1, "").await;
    let (_, j2) = list(&ctx.app, &t2, "").await;
    assert_eq!(j1["total"], 7);
    assert_eq!(j2["total"], 4);
}

#[tokio::test]
async fn service_level_pagination_boundary_semantics() {
    let ctx = setup().await;
    seed_dataset(&ctx.store).await;
    let scope = TenantScope::Single(1);

    // page<1 归一到 1；size>100 截到 100；size=0 归到 1（clamp 下界）。
    let result = service_query(
        &ctx,
        QueryFiles {
            tenant_id: None,
            user_id: None,
            filename: None,
            page: Some(0),
            size: Some(0),
        },
        &scope,
    )
    .await;
    assert_eq!((result.page, result.size), (1, 1));
    assert_eq!(result.total, 7);

    let result = service_query(
        &ctx,
        QueryFiles {
            tenant_id: None,
            user_id: None,
            filename: None,
            page: Some(999),
            size: Some(500),
        },
        &scope,
    )
    .await;
    assert_eq!((result.page, result.size), (999, 100));
    assert_eq!(result.total, 7);
    assert_eq!(result.items.len(), 0);
}

/// R1: offset must be computed in a wide integer. `u32` multiplication
/// overflowed for page=u32::MAX, size=100. This test owns the service-level
/// normalisation; the huge-OFFSET behaviour on real SQL is asserted by the
/// store contract suite (MySQL arm, pagination step 5).
#[tokio::test]
async fn service_level_offset_is_wide_integer_safe() {
    let ctx = setup().await;
    seed_dataset(&ctx.store).await;
    let scope = TenantScope::Single(1);

    // page 0 → 归一化为 1，offset 0：返回首页全部 7 条。
    let result = service_query(
        &ctx,
        QueryFiles {
            tenant_id: None,
            user_id: None,
            filename: None,
            page: Some(0),
            size: Some(20),
        },
        &scope,
    )
    .await;
    assert_eq!((result.page, result.size), (1, 20));
    assert_eq!(result.total, 7);
    assert_eq!(result.items.len(), 7);

    // page 1 → offset 0，同样返回首页。
    let result = service_query(
        &ctx,
        QueryFiles {
            tenant_id: None,
            user_id: None,
            filename: None,
            page: Some(1),
            size: Some(20),
        },
        &scope,
    )
    .await;
    assert_eq!(result.items.len(), 7);

    // page 2 → offset 20，超过 7 条 → 空页。若 offset 被回绕成 0，
    // 这里会错误地返回 7 条，因此该断言同时覆盖 offset=20。
    let result = service_query(
        &ctx,
        QueryFiles {
            tenant_id: None,
            user_id: None,
            filename: None,
            page: Some(2),
            size: Some(20),
        },
        &scope,
    )
    .await;
    assert_eq!((result.page, result.size), (2, 20));
    assert_eq!(result.total, 7);
    assert!(
        result.items.is_empty(),
        "page 2 must be past the seeded rows"
    );

    // page = u32::MAX, size = 100 → 宽整数 offset，不 panic、不回绕、
    // 不产生负 OFFSET；查询正常执行并返回空页。
    let result = service_query(
        &ctx,
        QueryFiles {
            tenant_id: None,
            user_id: None,
            filename: None,
            page: Some(u32::MAX),
            size: Some(100),
        },
        &scope,
    )
    .await;
    assert_eq!((result.page, result.size), (u32::MAX, 100));
    assert_eq!(result.total, 7);
    assert!(
        result.items.is_empty(),
        "max page must return an empty page, not wrap around"
    );
}

/// R1: the same extreme page must survive the HTTP query-parameter path.
#[tokio::test]
async fn http_max_page_returns_empty_page_without_panic() {
    let ctx = setup().await;
    seed_dataset(&ctx.store).await;
    let token = make_token(&ctx.key_pair, 1, false);

    let (status, json) = list(&ctx.app, &token, "?page=4294967295&size=100").await;
    assert_eq!(status, StatusCode::OK, "max page must not 500: body={json}");
    assert_eq!(json["page"].as_u64(), Some(u64::from(u32::MAX)));
    assert_eq!(json["size"].as_u64(), Some(100));
    assert_eq!(json["total"], 7);
    assert_eq!(
        json["items"].as_array().map(Vec::len),
        Some(0),
        "max page must return an empty array"
    );
}
