use idevance_audit_sdk::{AuditClient, LoginLogQuery, OperationLogQuery, RetentionPolicy};
use idevance_http_client::SdkError;
use serde_json::json;
use std::sync::{Arc, Mutex};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client_with_bearer(server: &MockServer, token: &str) -> AuditClient {
    let token = Arc::new(Mutex::new(Some(token.to_string())));
    AuditClient::new(server.uri(), move || token.lock().unwrap().clone())
}

#[tokio::test]
async fn query_login_logs_sends_get_and_parses_paged_response() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/audit/login"))
        .and(query_param("username", "alice"))
        .and(query_param("page", "1"))
        .and(query_param("size", "20"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "id": 1,
                "username": "alice",
                "success": true,
                "ip_address": "127.0.0.1",
                "request_id": "req-1",
                "created_at": "2026-07-01T00:00:00Z"
            }],
            "total": 1,
            "page": 1,
            "size": 20
        })))
        .mount(&server)
        .await;

    let client = client_with_bearer(&server, "test.jwt");
    let page = client
        .query_login_logs(&LoginLogQuery::new().username("alice").page(1).size(20))
        .await
        .unwrap();

    assert_eq!(page.total, 1);
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].username, "alice");
    assert!(page.items[0].success);
    assert_eq!(page.items[0].id, 1);
}

#[tokio::test]
async fn query_operation_logs_sends_get_and_parses_paged_response() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/audit/operation"))
        .and(query_param("action", "user.update"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "id": 42,
                "user_id": "u-1",
                "action": "user.update",
                "resource": "user/123",
                "request_id": "req-99",
                "created_at": "2026-07-02T00:00:00Z",
                "after_value": "{\"name\":\"new\"}",
                "resource_id": "u-123"
            }],
            "total": 1,
            "page": 0,
            "size": 20
        })))
        .mount(&server)
        .await;

    let client = client_with_bearer(&server, "test.jwt");
    let page = client
        .query_operation_logs(&OperationLogQuery::new().action("user.update"))
        .await
        .unwrap();

    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].user_id, "u-1");
    assert_eq!(
        page.items[0].after_value.as_deref(),
        Some("{\"name\":\"new\"}")
    );
    assert_eq!(page.items[0].resource_id.as_deref(), Some("u-123"));
}

#[tokio::test]
async fn trigger_cleanup_posts_and_returns_object() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/audit/retention/cleanup"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;

    let client = client_with_bearer(&server, "test.jwt");
    let result = client.trigger_cleanup().await.unwrap();

    assert!(result.is_object());
    assert_eq!(result.as_object().unwrap().len(), 0);
}

#[tokio::test]
async fn get_retention_policy_parses_complex_schema() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/audit/retention/policy"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "hot_days": 7,
            "warm_days": 30,
            "cold_days": 90,
            "archive_enabled": true,
            "purge_enabled": false
        })))
        .mount(&server)
        .await;

    let client = client_with_bearer(&server, "test.jwt");
    let policy = client.get_retention_policy().await.unwrap();

    assert_eq!(policy.hot_days, 7);
    assert_eq!(policy.warm_days, 30);
    assert_eq!(policy.cold_days, 90);
    assert!(policy.archive_enabled);
    assert!(!policy.purge_enabled);
}

#[tokio::test]
async fn query_login_logs_401_maps_to_auth_error() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/audit/login"))
        .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
        .mount(&server)
        .await;

    let client = client_with_bearer(&server, "expired.jwt");
    let err = client
        .query_login_logs(&LoginLogQuery::new())
        .await
        .expect_err("expected Auth error");

    match err {
        SdkError::Auth { status, .. } => assert_eq!(status, 401),
        other => panic!("expected SdkError::Auth, got {:?}", other),
    }
}

#[tokio::test]
async fn update_retention_policy_uses_put() {
    let server = MockServer::start().await;

    // 服务端只挂 PUT（routes/retention.rs：get + put，无 POST 分支）；
    // body 为全字段 RetentionPolicy（非 patch 语义）。
    Mock::given(method("PUT"))
        .and(path("/v1/audit/retention/policy"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "hot_days": 14,
            "warm_days": 60,
            "cold_days": 180,
            "archive_enabled": true,
            "purge_enabled": true
        })))
        .mount(&server)
        .await;

    let client = client_with_bearer(&server, "test.jwt");
    let new_policy = RetentionPolicy {
        hot_days: 14,
        warm_days: 60,
        cold_days: 180,
        archive_enabled: true,
        purge_enabled: true,
    };
    let updated = client.update_retention_policy(&new_policy).await.unwrap();

    assert_eq!(updated.hot_days, 14);
    assert!(updated.purge_enabled);
}

#[tokio::test]
async fn update_retention_policy_400_maps_to_validation_error() {
    let server = MockServer::start().await;

    // 服务端策略校验（warm > hot、cold > warm 等）失败返回 400 + CFG_VALID_*。
    Mock::given(method("PUT"))
        .and(path("/v1/audit/retention/policy"))
        .respond_with(ResponseTemplate::new(400).set_body_string(
            r#"{"error":"CFG_VALID_2003","detail":"warm_days must exceed hot_days"}"#,
        ))
        .mount(&server)
        .await;

    let client = client_with_bearer(&server, "test.jwt");
    let bad_policy = RetentionPolicy {
        hot_days: 30,
        warm_days: 30,
        cold_days: 90,
        archive_enabled: false,
        purge_enabled: false,
    };
    match client.update_retention_policy(&bad_policy).await {
        Err(SdkError::Validation { status, .. }) => assert_eq!(status, 400),
        other => panic!("expected SdkError::Validation, got {:?}", other.map(|_| ())),
    }
}

#[tokio::test]
async fn update_retention_policy_403_maps_to_auth_error() {
    let server = MockServer::start().await;

    // 非管理员更新策略：服务端 403 AUD_RET_3001。
    Mock::given(method("PUT"))
        .and(path("/v1/audit/retention/policy"))
        .respond_with(ResponseTemplate::new(403).set_body_string("admin only"))
        .mount(&server)
        .await;

    let client = client_with_bearer(&server, "readonly.jwt");
    let policy = RetentionPolicy {
        hot_days: 90,
        warm_days: 365,
        cold_days: 2555,
        archive_enabled: false,
        purge_enabled: false,
    };
    match client.update_retention_policy(&policy).await {
        Err(SdkError::Auth { status, .. }) => assert_eq!(status, 403),
        other => panic!("expected SdkError::Auth, got {:?}", other.map(|_| ())),
    }
}
