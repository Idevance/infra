//! WP-LMMS-CONSUMER-BOOTSTRAP-FIX1 §6：外部消费者 Audience Grant 授权矩阵。
//!
//! 首批消费者矩阵（任务书）：
//! | owner            | audience            |
//! |------------------|---------------------|
//! | ai-pm            | iam-service         |
//! | ai-pm            | file-service        |
//! | ai-pm            | audit-service       |
//! | ai-pm            | notification-service|
//! | artifact-service | file-service        |
//!
//! 证据目标：
//! 1. Bootstrap token 可换 service-jwt（每条授权矩阵内 200）；
//! 2. 未授权 audience 明确拒绝（403，fail-closed，无通配）；
//! 3. 不存在万能授权（ai-pm/artifact-service 对 token-service 等未授权
//!    audience 不可签发）；
//! 4. grant 经管理员 ops 创建（`system_managed=false`）且同事务落审计行。

mod common;

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use serde_json::{json, Value};
use token_service::models::bootstrap_token as bt;
use token_service::models::service_jwt_grant as grant;
use token_service::routes::service_jwt_grant_admin as grant_admin;
use tower::ServiceExt;

/// 任务书 §6 的授权矩阵。
const MATRIX: &[(&str, &str)] = &[
    ("ai-pm", "iam-service"),
    ("ai-pm", "file-service"),
    ("ai-pm", "audit-service"),
    ("ai-pm", "notification-service"),
    ("artifact-service", "file-service"),
];

/// 矩阵之外必须拒绝的探测（含 token-service 自身——消费者无权冒充平台内核）。
const DENIED_PROBES: &[(&str, &str)] = &[
    ("ai-pm", "token-service"),
    ("ai-pm", "prue_backend"),
    ("artifact-service", "iam-service"),
    ("artifact-service", "audit-service"),
];

fn service_actor() -> grant::Actor {
    grant::Actor::Service {
        subject: "ops-admin".into(),
    }
}

async fn seed_consumer(pool: &token_service::db::DbPool, owner: &str, plain: &str) {
    bt::seed_pairs(
        pool,
        vec![(
            std::borrow::Cow::Owned(owner.to_string()),
            std::borrow::Cow::Owned(plain.to_string()),
        )],
    )
    .await
    .expect("seed consumer identity");
}

async fn exchange(app: axum::Router, token: &str, aud: &str) -> (StatusCode, Value) {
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
async fn consumer_grant_matrix_authorized_audiences_exchange_denied_audiences_reject() {
    let pool = common::spawn_mysql().await;

    // 1. 两个消费者的服务身份（bootstrap token，摘要落库）。
    seed_consumer(&pool, "ai-pm", "matrix-tok-ai-pm").await;
    seed_consumer(&pool, "artifact-service", "matrix-tok-artifact").await;

    // 2. grant 经管理员 ops 创建（同事务审计，system_managed=false）。
    for (owner, audience) in MATRIX {
        let req = grant_admin::CreateServiceJwtGrantRequest {
            owner: (*owner).into(),
            audience: (*audience).into(),
        };
        let dto = grant_admin::ops::create(&pool, &req, &service_actor(), "req-matrix-create")
            .await
            .expect("grant create ok");
        assert_eq!(dto.status, "active");
        assert!(
            !dto.system_managed,
            "consumer grants must not be system-managed"
        );
    }

    // 3. 授权矩阵内：每个 (owner, audience) 都能换到 service-jwt。
    for (owner, audience) in MATRIX {
        let plain = match *owner {
            "ai-pm" => "matrix-tok-ai-pm",
            "artifact-service" => "matrix-tok-artifact",
            other => panic!("unexpected owner {other}"),
        };
        let app = token_service::service_jwt_routes(common::build_state(pool.clone()));
        let (status, body) = exchange(app, plain, audience).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "matrix ({owner} → {audience}) must exchange: {body}"
        );
        assert_eq!(body["token_type"], "Bearer");
    }

    // 4. 矩阵外：403 明确拒绝（fail-closed；签发面无通配、无隐式授权）。
    for (owner, audience) in DENIED_PROBES {
        let plain = match *owner {
            "ai-pm" => "matrix-tok-ai-pm",
            "artifact-service" => "matrix-tok-artifact",
            other => panic!("unexpected owner {other}"),
        };
        let app = token_service::service_jwt_routes(common::build_state(pool.clone()));
        let (status, body) = exchange(app, plain, audience).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "non-granted ({owner} → {audience}) must be denied: {body}"
        );
    }

    // 5. grant 创建走管理员授权面并落审计（同事务 success 行）。
    let audit = grant::list_audit(&pool, Some("ai-pm"), None, 50)
        .await
        .expect("list audit");
    let created = audit
        .iter()
        .filter(|a| a.action == "create" && a.result == "success")
        .count();
    assert_eq!(
        created, 4,
        "each matrix grant create must land one audit row"
    );
}

#[tokio::test]
async fn revoking_grant_immediately_stops_issuance() {
    let pool = common::spawn_mysql().await;
    seed_consumer(&pool, "artifact-service", "matrix-tok-artifact").await;
    let req = grant_admin::CreateServiceJwtGrantRequest {
        owner: "artifact-service".into(),
        audience: "file-service".into(),
    };
    grant_admin::ops::create(&pool, &req, &service_actor(), "req-revoke-create")
        .await
        .expect("grant create");

    // disable（管理员 ops，审计落行）→ 签发面立即拒绝。
    grant_admin::ops::set_status(
        &pool,
        "artifact-service",
        "file-service",
        "disabled",
        &service_actor(),
        "req-revoke-disable",
    )
    .await
    .expect("disable ok");
    let app = token_service::service_jwt_routes(common::build_state(pool.clone()));
    let (status, _) = exchange(app, "matrix-tok-artifact", "file-service").await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "disabled grant must stop issuance"
    );
}
