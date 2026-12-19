use chrono::Utc;
use idevance_notification_sdk::{
    CreateAnnouncement, ListAnnouncementsQuery, NotificationClient, ScopeInput, ScopeType,
};
use serde_json::json;
use std::sync::{Arc, Mutex};
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn bearer_client(server: &MockServer, token: &str) -> NotificationClient {
    let token = Arc::new(Mutex::new(Some(token.to_string())));
    NotificationClient::new(server.uri(), move || token.lock().unwrap().clone())
}

// 以下 mock 响应体对齐服务端真实结构（services/notification-service openapi.yaml）：
// 列表/详情项含 expire_at / read；创建返回 201 + {"id"}。

#[tokio::test]
async fn list_announcements_builds_query_and_parses_paged_response() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/notification/announcements"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "id": 1,
                "title": "Maintenance window",
                "body": "2026-07-20 02:00 UTC",
                "publish_at": "2026-07-18T00:00:00Z",
                "expire_at": null,
                "pinned": true,
                "popover": false,
                "status": "published",
                "created_by": "admin",
                "created_at": "2026-07-15T00:00:00Z",
                "read": false
            }],
            "total": 1,
            "page": 1,
            "size": 20
        })))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let page = client
        .list_announcements(&ListAnnouncementsQuery::new().pinned(true).page(1).size(20))
        .await
        .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.page, 1);
    assert_eq!(page.items[0].title, "Maintenance window");
    assert!(page.items[0].pinned);
    assert!(!page.items[0].read);
    assert_eq!(page.items[0].expire_at, None);
}

#[tokio::test]
async fn get_announcement_returns_single_announcement() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/notification/announcements/1"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 1,
            "title": "Welcome",
            "body": "Hello",
            "publish_at": "2026-07-15T00:00:00Z",
            "expire_at": "2027-07-15T00:00:00Z",
            "pinned": false,
            "popover": true,
            "status": "published",
            "created_by": "admin",
            "created_at": "2026-07-14T00:00:00Z",
            "read": true
        })))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let a = client.get_announcement(1).await.unwrap();
    assert_eq!(a.id, 1);
    assert!(a.popover);
    assert!(a.read, "read 标记必须解析");
    assert!(a.expire_at.is_some(), "expire_at 必须解析");
}

#[tokio::test]
async fn create_announcement_posts_typed_recipients_and_parses_id_only_response() {
    let server = MockServer::start().await;
    // 校验请求体里的强类型 recipients 序列化。
    Mock::given(method("POST"))
        .and(path("/v1/notification/announcements"))
        .and(header("authorization", "Bearer test.jwt"))
        .and(body_partial_json(json!({
            "recipients": [{ "scope_type": "user", "scope_id": "u1" }]
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 42 })))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let req = CreateAnnouncement {
        title: "New".into(),
        body: "Body".into(),
        publish_at: Utc::now(),
        expire_at: None,
        pinned: false,
        popover: false,
        recipients: vec![ScopeInput {
            scope_type: ScopeType::User,
            scope_id: "u1".into(),
        }],
    };
    let resp = client.create_announcement(&req).await.unwrap();
    assert_eq!(resp.id, 42, "服务端创建只返回 {{id}}");
}

#[tokio::test]
async fn publish_parses_id_status_user_count_result() {
    let server = MockServer::start().await;
    // 服务端 200 返回 {id,status,user_count}（rest.rs），不是完整 Announcement。
    Mock::given(method("POST"))
        .and(path("/v1/notification/announcements/1/publish"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "id": 1, "status": "published", "user_count": 3 })),
        )
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let result = client.publish(1).await.unwrap();
    assert_eq!(result.id, 1);
    assert_eq!(result.status, "published");
    assert_eq!(result.user_count, 3, "投递人数必须解析");
}

#[tokio::test]
async fn revoke_parses_id_status_result_and_404_maps_to_not_found() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/notification/announcements/7/revoke"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "id": 7, "status": "revoked" })),
        )
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let result = client.revoke(7).await.unwrap();
    assert_eq!(result.id, 7);
    assert_eq!(result.status, "revoked");

    // 服务端 revoke 受影响 0 行（未投递/跨租户）时 404。
    Mock::given(method("POST"))
        .and(path("/v1/notification/announcements/99/revoke"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({ "error": "not_found" })))
        .mount(&server)
        .await;
    match client.revoke(99).await {
        Err(idevance_notification_sdk::SdkError::NotFound { .. }) => {}
        other => panic!("expected SdkError::NotFound, got {:?}", other.map(|_| ())),
    }
}

#[tokio::test]
async fn unread_count_parses_count_field() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/notification/unread-count"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "count": 5 })))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let resp = client.unread_count().await.unwrap();
    assert_eq!(resp.count, 5);
}

#[tokio::test]
async fn create_rejects_403_as_auth_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/notification/announcements"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({ "error": "forbidden" })))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "test.jwt");
    let req = CreateAnnouncement {
        title: "New".into(),
        body: "Body".into(),
        publish_at: Utc::now(),
        expire_at: None,
        pinned: false,
        popover: false,
        recipients: vec![],
    };
    let err = client.create_announcement(&req).await.unwrap_err();
    assert!(matches!(
        err,
        idevance_notification_sdk::SdkError::Auth { status: 403, .. }
    ));
}

#[tokio::test]
async fn mark_read_and_mark_all_read_align_with_server() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/notification/announcements/42/read"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/notification/announcements/read-all"))
        .and(header("authorization", "Bearer test.jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true, "changed": 3})))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "test.jwt");
    client.mark_read(42).await.expect("mark_read 200");
    let res = client.mark_all_read().await.expect("mark_all_read 200");
    assert!(res.ok);
    assert_eq!(res.changed, 3);
}
