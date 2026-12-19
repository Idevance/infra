//! WP-LMMS-CONSUMER-BOOTSTRAP-FIX1：凭证安全全链路集成测试。
//!
//! 覆盖任务书 §5「凭证安全」：
//! - create / rotate / seed 写入 DB 的都是 SHA-256 摘要（无明文）；
//! - 管理面 create / rotate 响应明文仅返回一次（契约不变）；
//! - 正确明文 token 可换 service-jwt；错误 token 401 且响应不回显输入；
//! - rotate 后旧 token 失效、新 token 生效；grace>0 时 `#old` 行在宽限期内
//!   仍可认证；
//! - 禁用后不能再换 JWT。

mod common;

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use idevance_common_db::{db_execute, db_fetch_optional};
use idevance_common_jwt::verify_token;
use serde_json::{json, Value};
use token_service::models::bootstrap_token as bt;
use token_service::routes::bootstrap_token_admin as admin;
use tower::ServiceExt;

async fn stored_hash(pool: &token_service::db::DbPool, owner: &str) -> Option<String> {
    let row: Option<(String,)> = db_fetch_optional!(
        pool,
        (String,),
        "SELECT token_hash FROM token_bootstrap_tokens WHERE owner = ?",
        owner
    )
    .expect("query token_hash");
    row.map(|(h,)| h)
}

fn service_actor() -> bt::Actor {
    bt::Actor::Service {
        subject: "it-test".into(),
    }
}

async fn exchange_jwt(app: axum::Router, token: &str, aud: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri("/tokens/service-jwt")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"aud": aud, "tid": 1}).to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, parsed)
}

#[tokio::test]
async fn admin_create_stores_digest_and_plaintext_works_once() {
    let pool = common::spawn_mysql().await;
    let req = admin::CreateBootstrapTokenRequest {
        owner: "ai-pm".into(),
        expires_at: None,
    };
    let created = admin::ops::create(&pool, &req, &service_actor(), "req-create-1")
        .await
        .expect("create ok");
    assert_eq!(created.owner, "ai-pm");
    assert_eq!(created.token.len(), 40, "plaintext returned exactly once");

    // DB 只存摘要。
    let stored = stored_hash(&pool, "ai-pm").await.expect("row exists");
    assert_ne!(stored, created.token, "plaintext must not be stored");
    assert_eq!(stored, bt::digest_token(&created.token));

    // 明文可换 JWT（需 grant；ai-pm → file-service 显式授权）。
    db_execute!(
        &pool,
        "INSERT INTO token_service_jwt_grants (owner, audience, status, system_managed) \
         VALUES ('ai-pm', 'file-service', 'active', FALSE)"
    )
    .expect("insert grant");
    let app = token_service::service_jwt_routes(common::build_state(pool.clone()));
    let (status, body) = exchange_jwt(app, &created.token, "file-service").await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let cache = idevance_common_jwt::JWKSCache::from_pem(common::TEST_PUBLIC_PEM).unwrap();
    let claims = verify_token(
        body["access_token"].as_str().expect("jwt present"),
        &cache,
        Some("file-service"),
    )
    .await
    .expect("minted jwt must verify");
    assert_eq!(claims["sub"], "ai-pm");
}

#[tokio::test]
async fn rotate_invalidates_old_token_new_token_and_grace_row_work() {
    let pool = common::spawn_mysql().await;
    bt::seed_pairs(
        &pool,
        vec![(
            std::borrow::Cow::Borrowed("artifact-service"),
            std::borrow::Cow::Borrowed("art-v1"),
        )],
    )
    .await
    .expect("seed");
    // grant：artifact-service → file-service（任务书 P1 矩阵）。
    db_execute!(
        &pool,
        "INSERT INTO token_service_jwt_grants (owner, audience, status, system_managed) \
         VALUES ('artifact-service', 'file-service', 'active', FALSE)"
    )
    .expect("insert grant");

    // rotate（grace=3600s）：旧 token 进 `#old` 行，正式行换新摘要。
    let rotated = admin::ops::rotate(
        &pool,
        "artifact-service",
        3600,
        &service_actor(),
        "req-rot-1",
    )
    .await
    .expect("rotate ok");
    assert_ne!(rotated.token, "art-v1");
    assert!(rotated.old_token_expires_at.is_some(), "grace window set");

    // DB：正式行 + #old 行都存摘要，无明文。
    let main_hash = stored_hash(&pool, "artifact-service")
        .await
        .expect("main row");
    let old_hash = stored_hash(&pool, "artifact-service#old")
        .await
        .expect("grace row");
    assert_eq!(main_hash, bt::digest_token(&rotated.token));
    assert_eq!(old_hash, bt::digest_token("art-v1"));

    // 认证面：新 token 生效；旧 token 宽限期内仍生效；两者都到同一 canonical owner。
    let resolved_new = bt::find_active_owner_by_token(&pool, &rotated.token)
        .await
        .expect("auth new")
        .expect("new token authenticates");
    assert_eq!(resolved_new, "artifact-service");
    let resolved_old = bt::find_active_owner_by_token(&pool, "art-v1")
        .await
        .expect("auth old")
        .expect("old token within grace authenticates");
    assert_eq!(resolved_old, "artifact-service#old");

    // grace=0：旧 token 立即失效。
    let rotated2 = admin::ops::rotate(&pool, "artifact-service", 0, &service_actor(), "req-rot-2")
        .await
        .expect("rotate ok");
    let resolved_old_gone = bt::find_active_owner_by_token(&pool, "art-v1")
        .await
        .expect("auth old after grace=0");
    assert_eq!(resolved_old_gone, None, "grace=0 must kill the old token");
    assert_eq!(
        bt::find_active_owner_by_token(&pool, &rotated2.token)
            .await
            .expect("auth new2")
            .as_deref(),
        Some("artifact-service")
    );
}

#[tokio::test]
async fn disabled_token_cannot_exchange_and_wrong_token_is_401_without_echo() {
    let pool = common::spawn_mysql().await;
    bt::seed_pairs(
        &pool,
        vec![(
            std::borrow::Cow::Borrowed("ai-pm"),
            std::borrow::Cow::Borrowed("ai-pm-secret"),
        )],
    )
    .await
    .expect("seed");
    db_execute!(
        &pool,
        "INSERT INTO token_service_jwt_grants (owner, audience, status, system_managed) \
         VALUES ('ai-pm', 'file-service', 'active', FALSE)"
    )
    .expect("insert grant");
    let app = token_service::service_jwt_routes(common::build_state(pool.clone()));

    // 错误 token → 401，响应体是固定串，不回显输入。
    let (status, body) = exchange_jwt(app.clone(), "ai-pm-secret-wrong", "file-service").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let body_str = body.to_string();
    assert!(
        !body_str.contains("ai-pm-secret-wrong"),
        "401 must not echo the presented token: {body_str}"
    );

    // 禁用后：正确 token 也 401。
    let affected = db_execute!(
        &pool,
        "UPDATE token_bootstrap_tokens SET status = 'disabled' WHERE owner = 'ai-pm'"
    )
    .expect("disable");
    assert_eq!(affected, 1);
    let (status, _) = exchange_jwt(app, "ai-pm-secret", "file-service").await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "disabled token must not exchange"
    );
}

#[tokio::test]
async fn seeded_digest_path_exchanges_jwt_end_to_end() {
    // 全链路：JSON seed（摘要落库）→ handle_service_jwt 用 seed 里的明文换 JWT。
    let dir = std::env::temp_dir().join(format!("bt-auth-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("seed.json");
    std::fs::write(
        &path,
        r#"{"services":[{"owner":"artifact-service","token":"seed-plain-art"}]}"#,
    )
    .expect("write seed");

    let pool = common::spawn_mysql().await;
    let cfg = bt::SeedConfig::from_file(path.to_string_lossy().to_string());
    bt::seed_bootstrap_tokens_with(&pool, &cfg)
        .await
        .expect("seed");
    db_execute!(
        &pool,
        "INSERT INTO token_service_jwt_grants (owner, audience, status, system_managed) \
         VALUES ('artifact-service', 'file-service', 'active', FALSE)"
    )
    .expect("insert grant");

    assert_eq!(
        stored_hash(&pool, "artifact-service").await.as_deref(),
        Some(bt::digest_token("seed-plain-art").as_str())
    );
    let app = token_service::service_jwt_routes(common::build_state(pool));
    let (status, body) = exchange_jwt(app, "seed-plain-art", "file-service").await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["token_type"], "Bearer");
    let _ = std::fs::remove_file(&path);
}
