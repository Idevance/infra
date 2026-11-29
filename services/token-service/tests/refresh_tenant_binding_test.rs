//! WP-LMMS-REFRESH-TID-01：Refresh Token 租户绑定 handler 级测试。
//!
//! oneshot 直接打 Router（client_credentials_test.rs 房规）+ 真 MySQL +
//! 本地 mock IAM（axum serve 127.0.0.1:0，返回可控 claims JSON），验证
//! 刷新流程的租户一致性校验与轮换继承：失败场景（缺 tid / tid 不一致 /
//! IAM 无 tid）一律 401 且不签发任何新 token；成功场景新 refresh token
//! 继承已验证的 tid，purpose 语义保持。

mod common;

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Json,
};
use jwt_simple::prelude::*;
use serde_json::{json, Value};
use tower::ServiceExt;

use common::TEST_PRIVATE_PEM;

/// mock IAM：返回 `UserClaimsResponse` 形状的可控 JSON（token-service 只按
/// JSON 字段消费，`tid` 是本次修复的一致性校验对象）。
async fn spawn_mock_iam(response_body: Value) -> String {
    let app = axum::Router::new().route(
        "/internal/users/{user_id}/claims",
        axum::routing::get(move || async move { Json(response_body.clone()) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

fn app(state: token_service::TokenServerState) -> axum::Router {
    axum::Router::new()
        .route(
            "/tokens/refresh",
            axum::routing::post(token_service::routes::refresh::handle_refresh),
        )
        .with_state(state)
}

async fn build_state_with_iam(iam_body: Value) -> token_service::TokenServerState {
    let mut state = common::build_state(common::spawn_mysql().await);
    state.user_service_url = spawn_mock_iam(iam_body).await;
    state
}

async fn seed_refresh_client(pool: &token_service::db::DbPool, client_id: &str) {
    let c = token_service::models::oauth_client::Client {
        client_id: client_id.into(),
        client_secret_hash: token_service::secret::hash_client_secret("refresh-secret"),
        name: format!("{client_id}-name"),
        permissions: vec!["PM_MCP_READ".into()],
        grant_types: vec!["authorization_code".into(), "refresh_token".into()],
        access_token_ttl_sec: 3600,
        refresh_token_ttl_sec: 2592000,
        status: "active".into(),
        user_id: Some("usr-tenant-user".into()),
        expires_at: None,
    };
    token_service::service::oauth_client_svc::insert(pool, &c)
        .await
        .unwrap();
}

/// 用与 state 同源的 fixture 密钥签发 refresh token（issuer 必须与
/// build_state 的 `issuer_str` 一致才能通过 decode 验签）。
fn issue_refresh_token(tid: i64) -> (String, String) {
    let issuer = token_service::TokenIssuer::new(TEST_PRIVATE_PEM, "test-issuer").expect("issuer");
    issuer
        .issue_refresh_token(
            "usr-tenant-user",
            tid,
            Some(token_service::issuer::purpose::AUTH_CODE),
            86400,
        )
        .unwrap()
}

/// 手工签发任意 custom claims 的 refresh token（绕过 TokenIssuer），模拟
/// 修复前的旧 token（缺 tid）。签名必须能被 state keystore 验签，所以用
/// 同一 fixture 私钥 + 同一 issuer。
fn issue_legacy_refresh_token(custom: Value) -> String {
    let kp = RS256KeyPair::from_pem(TEST_PRIVATE_PEM).unwrap();
    let mut claims: JWTClaims<std::collections::HashMap<String, serde_json::Value>> =
        JWTClaims::new();
    claims.subject = Some("usr-tenant-user".to_string());
    claims.jwt_id = Some(uuid::Uuid::new_v4().to_string());
    claims.issuer = Some("test-issuer".to_string());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    claims.expires_at = Some(Duration::from_secs(now + 3600));
    claims.custom = custom
        .as_object()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    kp.sign(claims).unwrap()
}

async fn post_refresh(
    state: token_service::TokenServerState,
    refresh_token: &str,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri("/tokens/refresh")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "refresh_token": refresh_token,
                "client_id": "ak-refresh",
                "client_secret": "refresh-secret"
            })
            .to_string(),
        ))
        .unwrap();
    let resp = app(state).oneshot(req).await.unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, v)
}

fn iam_claims(tid: Value) -> Value {
    json!({
        "user_id": "usr-tenant-user",
        "username": "tenant-user",
        "nickname": "tenant-user",
        "email": null,
        "phone": null,
        "roles": ["viewer"],
        "permissions": ["PM_MCP_READ"],
        "tid": tid,
        "ct": false
    })
}

fn verify_refresh_claims(token: &str) -> JWTClaims<std::collections::HashMap<String, Value>> {
    let public_key = RS256PublicKey::from_pem(common::TEST_PUBLIC_PEM).unwrap();
    let options = VerificationOptions {
        allowed_issuers: Some(std::collections::HashSet::from(["test-issuer".to_string()])),
        ..Default::default()
    };
    public_key
        .verify_token::<std::collections::HashMap<String, Value>>(token, Some(options))
        .expect("verify rotated refresh token")
}

/// 成功刷新（T06 一致 + T09 轮换继承 + T10 purpose 语义保持）：
/// tid 一致 → 200；新 refresh token 继承同一 tid；purpose 沿家族继承；
/// jti 轮换；access token 带同一 tenant。
#[tokio::test]
async fn t06_t09_t10_refresh_succeeds_and_rotated_tokens_inherit_tid() {
    let state = build_state_with_iam(iam_claims(json!(7))).await;
    seed_refresh_client(&state.db, "ak-refresh").await;
    let (old_rt, _fam) = issue_refresh_token(7);
    let old_jti = verify_refresh_claims(&old_rt).jwt_id.unwrap();

    let (status, body) = post_refresh(state, &old_rt).await;
    assert_eq!(status, StatusCode::OK, "tid 一致必须刷新成功: {body}");
    assert_eq!(body["token_type"], "Bearer");

    // T09：新 refresh token 继承已验证的 tid
    let new_rt = body["refresh_token"].as_str().unwrap();
    let new_claims = verify_refresh_claims(new_rt);
    assert_eq!(
        new_claims.custom.get("tid").and_then(|v| v.as_i64()),
        Some(7),
        "轮换后的 refresh token 必须继承原 tid"
    );
    assert_ne!(
        new_claims.jwt_id.as_deref(),
        Some(old_jti.as_str()),
        "轮换必须产生新 jti"
    );

    // T10：purpose 语义保持——沿家族继承 auth_code
    assert_eq!(
        new_claims.custom.get("purpose").and_then(|v| v.as_str()),
        Some("auth_code"),
        "轮换不得改变 purpose 继承语义"
    );

    // 新 access token：tenant 来自 IAM（tid=7），purpose 不变
    let at = body["access_token"].as_str().unwrap();
    let at_claims = verify_refresh_claims(at);
    assert_eq!(
        at_claims.custom.get("tid").and_then(|v| v.as_i64()),
        Some(7)
    );
    assert_eq!(
        at_claims.custom.get("purpose").and_then(|v| v.as_str()),
        Some("auth_code")
    );
}

/// T07：token tid 与 IAM tenant 不一致 → 401，不签发任何新 token。
#[tokio::test]
async fn t07_refresh_rejects_tenant_mismatch() {
    let state = build_state_with_iam(iam_claims(json!(8))).await;
    seed_refresh_client(&state.db, "ak-refresh").await;
    let (old_rt, _fam) = issue_refresh_token(7);

    let (status, body) = post_refresh(state, &old_rt).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "tid 不一致必须 401");
    assert!(
        body.get("access_token").is_none() && body.get("refresh_token").is_none(),
        "失败时不得签发新 token: {body}"
    );
}

/// T08：IAM 未返回 tenant（缺 tid）→ 401，不签发任何新 token。
#[tokio::test]
async fn t08_refresh_rejects_missing_iam_tid() {
    let state = build_state_with_iam(iam_claims(json!(null))).await;
    seed_refresh_client(&state.db, "ak-refresh").await;
    let (old_rt, _fam) = issue_refresh_token(7);

    let (status, body) = post_refresh(state, &old_rt).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "IAM 缺 tid 必须 401");
    assert!(
        body.get("access_token").is_none() && body.get("refresh_token").is_none(),
        "失败时不得签发新 token: {body}"
    );
}

/// T02（handler 层）：缺 tid 的旧 token → 401（fail closed，不再默认租户 1）。
#[tokio::test]
async fn t02_refresh_rejects_legacy_token_without_tid() {
    let state = build_state_with_iam(iam_claims(json!(7))).await;
    seed_refresh_client(&state.db, "ak-refresh").await;
    // 修复前的旧 token：无 tid，其余合法
    let old_rt = issue_legacy_refresh_token(json!({
        "scope": "refresh",
        "family": uuid::Uuid::new_v4().to_string(),
        "purpose": "auth_code"
    }));

    let (status, body) = post_refresh(state, &old_rt).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "缺 tid 旧 token 必须 401");
    assert!(
        body.get("access_token").is_none() && body.get("refresh_token").is_none(),
        "失败时不得签发新 token: {body}"
    );
}

/// T03（handler 层）：tid 为字符串的 token → 401。
#[tokio::test]
async fn t03_refresh_rejects_string_tid() {
    let state = build_state_with_iam(iam_claims(json!(7))).await;
    seed_refresh_client(&state.db, "ak-refresh").await;
    let old_rt = issue_legacy_refresh_token(json!({
        "scope": "refresh",
        "family": uuid::Uuid::new_v4().to_string(),
        "tid": "7"
    }));

    let (status, _body) = post_refresh(state, &old_rt).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "字符串 tid 必须 401");
}
