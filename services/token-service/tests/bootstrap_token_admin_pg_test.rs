//! WP-LMMS-SERVICE-AUTH-FIX1：Bootstrap Token 管理权限闭环在 **PostgreSQL**
//! 方言上的核心矩阵复验（MySQL 侧全量用例见 `bootstrap_token_admin_test.rs`）。
//!
//! 覆盖：两层鉴权（401 / 403）、管理员完整操作流 + 审计落行、fail-closed
//! 空清单、denied 零业务副作用、`#old` canonical 等价、同事务审计。
//!
//! 走 **`TEST_PG_URL` 外部容器模式**（本环境 testcontainers 不可用）。
//! 无该变量时打印 `[skip]` 并直接返回，不失败。

#![cfg(feature = "postgres")]

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use idevance_common_db::{db_execute, db_fetch_all};
use serde_json::{json, Value};
use tower::ServiceExt;

mod common;

use common::{build_state, build_state_with_bootstrap_admins, TEST_PRIVATE_PEM};

// ── PG 夹具（与 pg_roundtrip_test.rs 同口径）────────────────────────────────

fn test_pg_url() -> Option<String> {
    match std::env::var("TEST_PG_URL") {
        Ok(url) if !url.trim().is_empty() => Some(url),
        _ => {
            eprintln!("[token_bt_admin_pg] TEST_PG_URL not set — skipped");
            None
        }
    }
}

fn with_db(url: &str, db_name: &str) -> String {
    let (base, _old) = url
        .rsplit_once('/')
        .expect("TEST_PG_URL must contain a /db");
    format!("{base}/{db_name}")
}

/// 建一个唯一数据库并返回连到它的 `DbPool`（已跑完 migrations）。
async fn fresh_pool() -> Option<token_service::db::DbPool> {
    let url = test_pg_url()?;
    let db_name = format!(
        "test_token_btadm_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );

    let admin = sqlx::PgPool::connect(&url).await.expect("admin connect pg");
    sqlx::query(&format!("CREATE DATABASE \"{db_name}\""))
        .execute(&admin)
        .await
        .expect("create test database");
    admin.close().await;

    let pool = idevance_common_db::init_pool(&with_db(&url, &db_name))
        .await
        .expect("init_pool on fresh pg db");
    token_service::db::ensure_schema(&pool)
        .await
        .expect("ensure_schema on pg");
    Some(pool)
}

// ── HTTP 夹具（与 bootstrap_token_admin_test.rs 同口径）──────────────────────

/// 管理员清单 = ["ops-service"] 的 app。
fn admin_app(pool: token_service::db::DbPool) -> axum::Router {
    token_service::routes::bootstrap_token_admin::routes(build_state_with_bootstrap_admins(
        pool,
        Vec::new(),
        vec!["ops-service"],
    ))
}

/// 签 aud=token-service、sub=<subject> 的 service-jwt。
fn subject_bearer(subject: &str) -> String {
    let now = chrono::Utc::now().timestamp();
    let claims = json!({
        "iss": "test-issuer",
        "sub": subject,
        "aud": "token-service",
        "tid": 0,
        "iat": now,
        "exp": now + 3600,
        "roles": ["service"],
    });
    idevance_common_jwt::sign_token_with_kid(
        TEST_PRIVATE_PEM,
        "default",
        &claims,
        std::time::Duration::from_secs(3600),
    )
    .expect("sign service jwt with subject")
}

/// 签 aud=<其他服务> 的 service-jwt（应被 aud 中间件拒绝）。
fn wrong_aud_bearer() -> String {
    token_service::mint_service_bearer(TEST_PRIVATE_PEM, "iam-service", 3600).unwrap()
}

async fn insert(pool: &token_service::db::DbPool, owner: &str, token: &str, status: &str) {
    db_execute!(
        pool,
        "INSERT INTO token_bootstrap_tokens (owner, token_hash, status) VALUES (?, ?, ?)",
        owner,
        token,
        status
    )
    .expect("insert bootstrap token");
}

#[derive(Debug, sqlx::FromRow)]
struct OwnerRow {
    owner: String,
    token_hash: String,
    status: String,
}

async fn all_rows(pool: &token_service::db::DbPool) -> Vec<OwnerRow> {
    db_fetch_all!(
        pool,
        OwnerRow,
        "SELECT owner, token_hash, status FROM token_bootstrap_tokens ORDER BY owner"
    )
    .expect("fetch bootstrap token rows")
}

fn req(method: &str, uri: &str, bearer: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(t) = bearer {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    b.body(match body {
        Some(v) => Body::from(v.to_string()),
        None => Body::empty(),
    })
    .expect("build request")
}

async fn json_body(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .expect("read body");
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

// ── 用例 ─────────────────────────────────────────────────────────────────────

/// 无 Bearer / 错 audience → 401；有效 audience 但清单外主体 → 403。
#[tokio::test]
async fn pg_auth_layers_reject_without_admin() {
    let Some(pool) = fresh_pool().await else {
        return;
    };
    let app = admin_app(pool);

    let resp = app
        .clone()
        .oneshot(req("GET", "/admin/bootstrap-tokens", None, None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let resp = app
        .clone()
        .oneshot(req(
            "GET",
            "/admin/bootstrap-tokens",
            Some(&wrong_aud_bearer()),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    for (method, uri, body) in [
        ("GET", "/admin/bootstrap-tokens", None),
        ("GET", "/admin/bootstrap-tokens/iam-service", None),
        (
            "POST",
            "/admin/bootstrap-tokens",
            Some(json!({"owner": "new-svc"})),
        ),
        ("POST", "/admin/bootstrap-tokens/iam-service/rotate", None),
        (
            "PUT",
            "/admin/bootstrap-tokens/iam-service/status",
            Some(json!({"status": "disabled"})),
        ),
        ("DELETE", "/admin/bootstrap-tokens/iam-service", None),
    ] {
        let resp = app
            .clone()
            .oneshot(req(
                method,
                uri,
                Some(&subject_bearer("payment-service")),
                body,
            ))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{method} {uri} must be denied for non-admin subject"
        );
    }
}

/// 空清单 fail-closed：管理员主体（token-service）也被全拒。
#[tokio::test]
async fn pg_empty_admin_list_fails_closed() {
    let Some(pool) = fresh_pool().await else {
        return;
    };
    let app = token_service::routes::bootstrap_token_admin::routes(build_state(pool));
    let bearer = subject_bearer("token-service");
    let resp = app
        .oneshot(req("GET", "/admin/bootstrap-tokens", Some(&bearer), None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

/// 管理员（ops-service）完整操作流 + 每步审计落行（同事务）；
/// 审计内容不含凭据材料。
#[tokio::test]
async fn pg_admin_full_lifecycle_is_audited() {
    let Some(pool) = fresh_pool().await else {
        return;
    };
    let app = admin_app(pool.clone());
    let bearer = subject_bearer("ops-service");

    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            "/admin/bootstrap-tokens",
            Some(&bearer),
            Some(json!({"owner": "svc-a"})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let token = json_body(resp).await["token"].as_str().unwrap().to_string();

    let resp = app
        .clone()
        .oneshot(req(
            "POST",
            "/admin/bootstrap-tokens/svc-a/rotate?grace_period_sec=300",
            Some(&bearer),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let rotated = json_body(resp).await;
    assert_ne!(rotated["token"].as_str().unwrap(), token);

    let resp = app
        .clone()
        .oneshot(req(
            "PUT",
            "/admin/bootstrap-tokens/svc-a/status",
            Some(&bearer),
            Some(json!({"status": "disabled"})),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app
        .clone()
        .oneshot(req(
            "DELETE",
            "/admin/bootstrap-tokens/svc-a",
            Some(&bearer),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(all_rows(&pool).await.is_empty());

    // rotate 宽限期行也随 delete 一并清理。
    let audits = token_service::models::bootstrap_token::list_audit(&pool, Some("svc-a"), 50)
        .await
        .expect("list audit");
    let success: Vec<&str> = audits
        .iter()
        .filter(|r| r.result == "success")
        .map(|r| r.action.as_str())
        .collect();
    assert_eq!(
        success,
        vec!["delete", "disable", "rotate", "create"],
        "success audit rows expected, got {success:?}"
    );
    for r in &audits {
        assert_eq!(r.actor_id, "ops-service");
        for field in [r.detail.as_str(), r.result.as_str(), r.owner.as_str()] {
            assert!(!field.contains(&token), "audit must not contain token");
        }
    }
}

/// denied 零业务副作用 + denied 审计落行（PG 方言）。
#[tokio::test]
async fn pg_denied_requests_have_no_side_effects() {
    let Some(pool) = fresh_pool().await else {
        return;
    };
    insert(&pool, "iam-service", "bt-iam-secret", "active").await;
    let app = admin_app(pool.clone());
    let bearer = subject_bearer("payment-service");

    for (method, uri, body) in [
        (
            "POST",
            "/admin/bootstrap-tokens",
            Some(json!({"owner": "fresh-svc"})),
        ),
        ("POST", "/admin/bootstrap-tokens/iam-service/rotate", None),
        (
            "PUT",
            "/admin/bootstrap-tokens/iam-service/status",
            Some(json!({"status": "disabled"})),
        ),
        ("DELETE", "/admin/bootstrap-tokens/iam-service", None),
    ] {
        let resp = app
            .clone()
            .oneshot(req(method, uri, Some(&bearer), body))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{method} {uri}");
    }

    let after = all_rows(&pool).await;
    assert_eq!(after.len(), 1, "no row may be added or removed");
    assert_eq!(after[0].owner, "iam-service");
    assert_eq!(after[0].token_hash, "bt-iam-secret");
    assert_eq!(after[0].status, "active");

    let audits = token_service::models::bootstrap_token::list_audit(&pool, None, 50)
        .await
        .expect("list audit");
    let actions: Vec<&str> = audits
        .iter()
        .filter(|r| r.result == "denied" && r.actor_id == "payment-service")
        .map(|r| r.action.as_str())
        .collect();
    assert!(actions.contains(&"create"), "denied actions: {actions:?}");
    assert!(actions.contains(&"rotate"), "denied actions: {actions:?}");
    assert!(actions.contains(&"disable"), "denied actions: {actions:?}");
    assert!(actions.contains(&"delete"), "denied actions: {actions:?}");
}

/// `ops-service#old` 与 `ops-service` canonical 等价（PG 方言）。
#[tokio::test]
async fn pg_grace_subject_is_canonical_equivalent() {
    let Some(pool) = fresh_pool().await else {
        return;
    };
    let app = admin_app(pool);
    let resp = app
        .oneshot(req(
            "GET",
            "/admin/bootstrap-tokens",
            Some(&subject_bearer("ops-service#old")),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}
