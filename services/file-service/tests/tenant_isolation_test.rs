//! Phase 8.3-fu2: cross-tenant file isolation on the HTTP path.
//!
//! 2026-11-07 mesh-only ruling: /file/* only accepts service-jwts
//! (aud=file-service); callers assert tenant scope via `tid`/`ct`.
//! Validates that the file-service correctly applies tenant_id filter:
//! - caller with ct=true (platform-admin class service) reads any tenant
//! - tenant-scoped caller only sees files in their own tenant
//! - user-jwt (aud=coder-micro-services) is rejected outright (401)
#![allow(deprecated)]
mod common;

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use digua_common_jwt::JWKSCache;
use digua_jwt_ctx::Principal;
use file_service::routes::{self, create_state};
use file_service::storage::ObjectStore;
use jwt_simple::prelude::*;
use std::collections::HashMap;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

struct Ctx {
    app: axum::Router,
    pool: sqlx::MySqlPool,
    key_pair: Arc<RS256KeyPair>,
}

async fn setup() -> Ctx {
    let h = common::spawn_mysql().await;
    let pool = h.pool;
    let key_pair = Arc::new(RS256KeyPair::generate(2048).unwrap());
    // 注册公钥到 JWKSCache：HTTP 路径上 Principal::from_request_parts 会
    // verify_token，cache 找不到公钥就 401。
    let public_pem = key_pair.public_key().to_pem().unwrap();
    let jwks = Arc::new(JWKSCache::from_pem(&public_pem).unwrap());
    let app = build_app(pool.clone(), h.storage, jwks);
    Ctx {
        app,
        pool,
        key_pair,
    }
}

fn build_app(
    pool: sqlx::MySqlPool,
    storage: Arc<dyn ObjectStore>,
    jwks: Arc<JWKSCache>,
) -> axum::Router {
    let state = create_state(
        // create_state 吃 DbPool（S3 双方言改造）；fixture 保证是 MySQL 池。
        digua_common_db::DbPool::Mysql(pool),
        storage,
        "http://test/file/".into(),
        100 * 1024 * 1024,
        jwks,
    );
    routes::routes(state)
}

/// Insert a file row directly, bypassing upload flow (faster, isolates HTTP-path test).
async fn seed_file(pool: &sqlx::MySqlPool, tenant_id: i64) -> String {
    let id = Uuid::new_v4().to_string();
    let storage_path = format!("test/{}-seed.txt", id);
    sqlx::query(
        r#"INSERT INTO file_files
           (id, filename, content_type, size, hash, storage_path, tenant_id, user_id, is_temporary, expires_at, created_at, updated_at)
           VALUES (?, 'seed.txt', 'text/plain', 0, NULL, ?, ?, 'seed-user', 0, NULL, NOW(), NOW())"#,
    )
    .bind(&id)
    .bind(&storage_path)
    .bind(tenant_id)
    .execute(pool)
    .await
    .expect("seed file row");
    id
}

/// Build a service-jwt (aud=file-service) with the given tenant_id and
/// cross_tenant flag — the only token shape /file/* accepts since the
/// 2026-11-07 mesh-only ruling.
fn make_token(key_pair: &RS256KeyPair, caller: &str, tenant_id: i64, cross_tenant: bool) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let mut custom = HashMap::new();
    custom.insert("tid".to_string(), serde_json::json!(tenant_id));
    custom.insert("ct".to_string(), serde_json::json!(cross_tenant));
    custom.insert("roles".to_string(), serde_json::json!(["service"]));

    let mut claims: JWTClaims<HashMap<String, serde_json::Value>> = JWTClaims::new();
    claims.subject = Some(caller.to_string());
    claims.audiences = Some(Audiences::AsString("file-service".to_string()));
    claims.issued_at = Some(coarsetime::Duration::from_secs(now));
    claims.expires_at = Some(coarsetime::Duration::from_secs(now + 3600));
    claims.custom = custom;

    key_pair.sign(claims).unwrap()
}

/// User-shaped JWT (aud=coder-micro-services) — must be rejected on /file/*.
fn make_user_token(key_pair: &RS256KeyPair, user_id: &str, tenant_id: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let mut custom = HashMap::new();
    custom.insert("tid".to_string(), serde_json::json!(tenant_id));

    let mut claims: JWTClaims<HashMap<String, serde_json::Value>> = JWTClaims::new();
    claims.subject = Some(user_id.to_string());
    claims.audiences = Some(Audiences::AsString("coder-micro-services".to_string()));
    claims.issued_at = Some(coarsetime::Duration::from_secs(now));
    claims.expires_at = Some(coarsetime::Duration::from_secs(now + 3600));
    claims.custom = custom;

    key_pair.sign(claims).unwrap()
}

/// Verify the JWT roundtrips through Principal correctly (sanity check on test setup).
fn verify_principal(token: &str, expected_tenant: i64, expected_cross: bool) {
    let p = Principal::from_jwt_payload(token).expect("decode principal");
    assert_eq!(p.tenant_id, expected_tenant, "tenant_id mismatch");
    assert_eq!(p.cross_tenant, expected_cross, "cross_tenant mismatch");
}

#[tokio::test]
async fn platform_admin_cross_tenant_file() {
    let ctx = setup().await;

    let t1_file = seed_file(&ctx.pool, 1).await;
    let t2_file = seed_file(&ctx.pool, 2).await;

    // 1. platform_admin (cross_tenant=true) reads both files
    let admin_token = make_token(&ctx.key_pair, "platform_admin", 1, true);
    verify_principal(&admin_token, 1, true);

    let resp = ctx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/file/{}/info", t1_file))
                .header("Authorization", format!("Bearer {}", admin_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let st = resp.status();
    let body = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
    let info: serde_json::Value = serde_json::from_slice(&body).unwrap_or_else(|_| {
        panic!(
            "t1 GET status={} body={:?}",
            st,
            String::from_utf8_lossy(&body)
        )
    });
    assert_eq!(
        st,
        StatusCode::OK,
        "platform_admin must read t1 file: body={:?}",
        info
    );
    assert_eq!(info["tenant_id"], 1);

    let resp = ctx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/file/{}/info", t2_file))
                .header("Authorization", format!("Bearer {}", admin_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let st = resp.status();
    let body = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
    let info: serde_json::Value = serde_json::from_slice(&body).unwrap_or_else(|_| {
        panic!(
            "t2 GET status={} body={:?}",
            st,
            String::from_utf8_lossy(&body)
        )
    });
    assert_eq!(st, StatusCode::OK, "platform_admin must read t2 file");
    assert_eq!(info["tenant_id"], 2);

    // 2. tenant-1 user cannot read t2 file (and_tenant filter)
    let t1_token = make_token(&ctx.key_pair, "user-1", 1, false);
    verify_principal(&t1_token, 1, false);

    let resp = ctx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/file/{}/info", t2_file))
                .header("Authorization", format!("Bearer {}", t1_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "tenant-1 user must not see tenant-2 file"
    );

    // 3. tenant-1 user CAN read their own file
    let resp = ctx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/file/{}/info", t1_file))
                .header("Authorization", format!("Bearer {}", t1_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "tenant-1 user reads own file"
    );

    // 4. tenant-2 user cannot read t1 file
    let t2_token = make_token(&ctx.key_pair, "user-2", 2, false);
    verify_principal(&t2_token, 2, false);

    let resp = ctx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/file/{}/info", t1_file))
                .header("Authorization", format!("Bearer {}", t2_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "tenant-2 user must not see tenant-1 file"
    );
}

/// Regression for the 2026-11-07 mesh-only ruling: a user-jwt
/// (aud=coder-micro-services) must get 401 on /file/* — the aud gate
/// rejects it before any tenant filtering happens.
#[tokio::test]
async fn user_jwt_rejected_on_file_routes() {
    let ctx = setup().await;

    let t1_file = seed_file(&ctx.pool, 1).await;
    let user_token = make_user_token(&ctx.key_pair, "user-1", 1);

    let resp = ctx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/file/{}/info", t1_file))
                .header("Authorization", format!("Bearer {}", user_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "user-jwt must not reach file routes"
    );

    // presign creation is service-only too
    let resp = ctx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/file/presign")
                .header("Authorization", format!("Bearer {}", user_token))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({"file_id": t1_file, "operation": "get"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "user-jwt must not create presign urls"
    );
}
/// FIX1-3.1：CrossTenant（ct=true）上传必须显式拒绝（403），
/// 不得静默落到租户 1（回归 `scope.tenant_id().unwrap_or(1)`）。
#[tokio::test]
async fn cross_tenant_upload_is_rejected() {
    let ctx = setup().await;
    let admin_token = make_token(&ctx.key_pair, "platform_admin", 1, true);

    let boundary = "----fix1ct";
    let metadata = r#"{"filename":"ct.txt","content_type":"text/plain"}"#;
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"metadata\"\r\n\r\n{metadata}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"ct.txt\"\r\n\r\nct-bytes\r\n--{boundary}--\r\n"
    );

    let resp = ctx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/file/upload")
                .header("Authorization", format!("Bearer {}", admin_token))
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "CrossTenant upload must be rejected with 403"
    );

    let (rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM file_files")
        .fetch_one(&ctx.pool)
        .await
        .unwrap();
    assert_eq!(rows, 0, "拒绝后不得留下任何文件记录（含租户 1）");
}

/// FIX1-3.1：租户 A 不能删除租户 B 的文件（delete 走 get_file_info 的
/// and_tenant，跨租户 404 短路，DB 行保留）。
#[tokio::test]
async fn tenant_a_cannot_delete_tenant_b_file() {
    let ctx = setup().await;

    let t2_file = seed_file(&ctx.pool, 2).await;
    let t1_token = make_token(&ctx.key_pair, "user-1", 1, false);

    let resp = ctx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/file/{}", t2_file))
                .header("Authorization", format!("Bearer {}", t1_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "tenant-1 must not delete tenant-2 file"
    );

    let (rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM file_files WHERE id = ?")
        .bind(&t2_file)
        .fetch_one(&ctx.pool)
        .await
        .unwrap();
    assert_eq!(rows, 1, "tenant-2 文件必须原样保留");
}

/// FIX1-3.1：缺失租户上下文（无 Authorization）必须 fail closed（401），
/// 不得以任何默认租户进入业务路径。
#[tokio::test]
async fn missing_authorization_is_rejected() {
    let ctx = setup().await;
    let t1_file = seed_file(&ctx.pool, 1).await;

    let resp = ctx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/file/list")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "list needs auth");

    let resp = ctx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/file/{}", t1_file))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "download needs auth"
    );

    let resp = ctx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/file/upload")
                .header("content-type", "multipart/form-data; boundary=x")
                .body(Body::from("--x--\r\n"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "upload needs auth");

    let (rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM file_files")
        .fetch_one(&ctx.pool)
        .await
        .unwrap();
    assert_eq!(rows, 1, "只有 seed 的一行，无 Authorization 不得写入");
}
