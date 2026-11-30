//! WP-LMMS-FILE-SERVICE-CORRECTNESS-FIX1 (3.4):
//! 上传必须基于实际上传内容计算 SHA-256 并持久化；上传失败不得留下
//! 成功记录。真实 MySQL + 真实 LocalStorage，HTTP multipart 路径。
#![allow(deprecated)]
mod common;

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
};
use bytes::Bytes;
use digua_common_jwt::JWKSCache;
use file_service::routes::{self, create_state};

use jwt_simple::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use tower::ServiceExt;

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    format!("{digest:x}")
}

struct Ctx {
    app: axum::Router,
    pool: sqlx::MySqlPool,
    key_pair: Arc<RS256KeyPair>,
}

async fn setup_with_max_size(max_file_size: u64) -> Ctx {
    let h = common::spawn_mysql().await;
    let pool = h.pool;
    let key_pair = Arc::new(RS256KeyPair::generate(2048).unwrap());
    let public_pem = key_pair.public_key().to_pem().unwrap();
    let jwks = Arc::new(JWKSCache::from_pem(&public_pem).unwrap());
    let state = create_state(
        digua_common_db::DbPool::Mysql(pool.clone()),
        h.storage,
        "http://test/file/".into(),
        max_file_size,
        jwks,
    );
    Ctx {
        app: routes::routes(state),
        pool,
        key_pair,
    }
}

async fn setup() -> Ctx {
    setup_with_max_size(100 * 1024 * 1024).await
}

fn make_token(key_pair: &RS256KeyPair, tenant_id: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut custom = HashMap::new();
    custom.insert("tid".to_string(), serde_json::json!(tenant_id));
    let mut claims: JWTClaims<HashMap<String, serde_json::Value>> = JWTClaims::new();
    claims.subject = Some("caller".to_string());
    claims.audiences = Some(Audiences::AsString("file-service".to_string()));
    claims.issued_at = Some(coarsetime::Duration::from_secs(now));
    claims.expires_at = Some(coarsetime::Duration::from_secs(now + 3600));
    claims.custom = custom;
    key_pair.sign(claims).unwrap()
}

fn multipart_body(filename: &str, data: &[u8]) -> Bytes {
    let metadata =
        serde_json::json!({ "filename": filename, "content_type": "application/octet-stream" });
    let mut body = Vec::new();
    let boundary = "----fix1boundary";
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"metadata\"\r\n\r\n");
    body.extend_from_slice(metadata.to_string().as_bytes());
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(data);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    Bytes::from(body)
}

async fn upload(
    app: &axum::Router,
    token: &str,
    filename: &str,
    data: &[u8],
) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/file/upload")
                .header("Authorization", format!("Bearer {token}"))
                .header(
                    header::CONTENT_TYPE,
                    "multipart/form-data; boundary=----fix1boundary",
                )
                .body(Body::from(multipart_body(filename, data)))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let body = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    (status, json)
}

async fn count_rows(pool: &sqlx::MySqlPool) -> i64 {
    let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM file_files")
        .fetch_one(pool)
        .await
        .expect("count");
    n
}

async fn db_hash(pool: &sqlx::MySqlPool, id: &str) -> Option<String> {
    let (h,): (Option<String>,) = sqlx::query_as("SELECT hash FROM file_files WHERE id = ?")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("fetch hash");
    h
}

#[tokio::test]
async fn upload_persists_sha256_of_known_content() {
    let ctx = setup().await;
    let token = make_token(&ctx.key_pair, 1);
    let content = b"hello world";

    let (status, json) = upload(&ctx.app, &token, "known.txt", content).await;
    assert_eq!(status, StatusCode::OK, "body={json}");
    let id = json["id"].as_str().expect("id").to_string();

    let expected = sha256_hex(content);
    assert_eq!(
        json["hash"].as_str().unwrap(),
        expected,
        "响应 hash 必须是内容的 SHA-256"
    );
    assert_eq!(
        db_hash(&ctx.pool, &id).await.as_deref(),
        Some(expected.as_str()),
        "DB 持久化 hash 必须与内容一致"
    );
    assert_eq!(json["tenant_id"], 1, "tenant_id 来自 scope");
    assert_eq!(json["size"], content.len() as i64);
}

#[tokio::test]
async fn empty_file_hashes_to_sha256_of_empty() {
    let ctx = setup().await;
    let token = make_token(&ctx.key_pair, 1);

    let (status, json) = upload(&ctx.app, &token, "empty.txt", b"").await;
    assert_eq!(status, StatusCode::OK, "body={json}");
    let id = json["id"].as_str().expect("id").to_string();

    let expected = sha256_hex(b"");
    assert_eq!(json["hash"].as_str().unwrap(), expected);
    assert_eq!(
        db_hash(&ctx.pool, &id).await.as_deref(),
        Some(expected.as_str())
    );
}

#[tokio::test]
async fn different_content_produces_different_hash() {
    let ctx = setup().await;
    let token = make_token(&ctx.key_pair, 1);

    let (s1, j1) = upload(&ctx.app, &token, "a.txt", b"content-a").await;
    let (s2, j2) = upload(&ctx.app, &token, "b.txt", b"content-b").await;
    assert_eq!((s1, s2), (StatusCode::OK, StatusCode::OK));
    let h1 = j1["hash"].as_str().unwrap();
    let h2 = j2["hash"].as_str().unwrap();
    assert_ne!(h1, h2);
    assert_eq!(h1, sha256_hex(b"content-a").as_str());
    assert_eq!(h2, sha256_hex(b"content-b").as_str());

    // 同内容同哈希（确定性）
    let (_, j3) = upload(&ctx.app, &token, "a-copy.txt", b"content-a").await;
    assert_eq!(j3["hash"].as_str().unwrap(), h1);
}

#[tokio::test]
async fn oversize_upload_leaves_no_success_record() {
    // max_file_size = 8 字节：上传 9 字节必须失败且不留记录。
    let ctx = setup_with_max_size(8).await;
    let token = make_token(&ctx.key_pair, 1);

    let (status, json) = upload(&ctx.app, &token, "big.bin", b"123456789").await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "body={json}");
    assert_eq!(count_rows(&ctx.pool).await, 0, "失败上传不得产生成功记录");

    // 临界值：恰好 8 字节成功（含 hash）
    let (status, json) = upload(&ctx.app, &token, "exact.bin", b"12345678").await;
    assert_eq!(status, StatusCode::OK, "body={json}");
    assert_eq!(json["hash"].as_str().unwrap(), sha256_hex(b"12345678"));
}

#[tokio::test]
async fn hash_is_content_based_not_filename_based() {
    let ctx = setup().await;
    let token = make_token(&ctx.key_pair, 1);

    // 同内容不同文件名 → 同哈希（哈希不依赖文件名）
    let (_, j1) = upload(&ctx.app, &token, "name-one.txt", b"same-bytes").await;
    let (_, j2) = upload(&ctx.app, &token, "name-two.txt", b"same-bytes").await;
    assert_eq!(j1["hash"].as_str().unwrap(), j2["hash"].as_str().unwrap());
    assert_eq!(j1["hash"].as_str().unwrap(), sha256_hex(b"same-bytes"));
}
