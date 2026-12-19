use idevance_http_client::SdkError;
use idevance_iam_sdk::{
    CreateRoleRequest, CreateUserRequest, IamClient, ListPermissionsQuery, ListRolesQuery,
    ListUsersQuery, UpdateRoleRequest, UpdateUserRequest,
};
use serde_json::json;
use std::sync::{Arc, Mutex};
use wiremock::matchers::{body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn bearer_client(server: &MockServer, token: &str) -> IamClient {
    let token = Arc::new(Mutex::new(Some(token.to_string())));
    IamClient::new(server.uri(), move || token.lock().unwrap().clone())
}

// 契约基准：网关公共入口 /v1/iam/*（examples/docker-deploy*/config/api-gateway/routes/），
// 请求/响应形状对齐 services/iam-service/src/{routes,dto}。

#[tokio::test]
async fn login_posts_credentials_and_returns_tokens() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/iam/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "at-1",
            "refresh_token": "rt-1",
            "token_type": "Bearer",
            "expires_in": 3600,
            "user": {
                "id": "u-1",
                "username": "alice",
                "nickname": "Alice",
                "roles": ["admin"],
                "permissions": ["iam:user:read"]
            }
        })))
        .mount(&server)
        .await;

    let (client, login) = IamClient::login(server.uri(), "alice", "secret")
        .await
        .unwrap();
    assert_eq!(login.access_token, "at-1");
    assert_eq!(login.user.username, "alice");
    assert_eq!(login.user.id, "u-1");
    assert_eq!(
        client.base_url().trim_end_matches('/'),
        server.uri().trim_end_matches('/')
    );
}

#[tokio::test]
async fn refresh_posts_refresh_token_and_parses_login_shaped_response() {
    let server = MockServer::start().await;

    // 服务端 refresh 返回 LoginResponse（含 user），与 login 同构。
    Mock::given(method("POST"))
        .and(path("/v1/iam/auth/refresh"))
        .and(header("authorization", "Bearer at-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "at-2",
            "refresh_token": "rt-2",
            "token_type": "Bearer",
            "expires_in": 3600,
            "user": {
                "id": "u-1",
                "username": "alice",
                "nickname": "Alice",
                "roles": ["admin"],
                "permissions": []
            }
        })))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    let refresh = client.refresh("rt-1").await.unwrap();
    assert_eq!(refresh.access_token, "at-2");
    assert_eq!(refresh.refresh_token, "rt-2");
    assert_eq!(
        refresh.user.expect("refresh 必须解析出 user").username,
        "alice"
    );
}

#[tokio::test]
async fn list_users_sends_org_unit_filter_and_parses_paged_response() {
    let server = MockServer::start().await;

    // 服务端参数名是 org_unit_id（UserQuery）；旧 SDK 发 dept_id 会被忽略。
    Mock::given(method("GET"))
        .and(path("/v1/iam/users"))
        .and(query_param("keyword", "alice"))
        .and(query_param("org_unit_id", "ou-9"))
        .and(query_param("page", "1"))
        .and(query_param("size", "20"))
        .and(header("authorization", "Bearer at-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "id": "u-1",
                "username": "alice",
                "nickname": "Alice",
                "status": "active",
                "email_verified": true,
                "phone_verified": false,
                "last_login_at": "2026-11-01T00:00:00Z",
                "last_login_ip": "10.0.0.2"
            }],
            "total": 1,
            "page": 1,
            "size": 20
        })))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    let page = client
        .list_users(
            &ListUsersQuery::new()
                .keyword("alice")
                .org_unit_id("ou-9")
                .page(1)
                .size(20),
        )
        .await
        .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].username, "alice");
    assert_eq!(page.items[0].status.as_deref(), Some("active"));
    assert!(page.items[0].email_verified);
    assert_eq!(
        page.items[0].last_login_ip.as_deref(),
        Some("10.0.0.2"),
        "服务端 UserResponse 的 last_login_* 必须解析"
    );
}

#[tokio::test]
async fn create_user_posts_aligned_body_and_returns_user_response() {
    let server = MockServer::start().await;

    // 请求体形状对齐服务端 CreateUserRequest：
    // password 可选、role_ids 数组、无 tenant_slug。
    Mock::given(method("POST"))
        .and(path("/v1/iam/users"))
        .and(header("authorization", "Bearer at-1"))
        .and(body_partial_json(json!({
            "username": "bob",
            "nickname": "Bob",
            "role_ids": ["r-1", "r-2"],
            "send_invitation": true
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "u-new",
            "username": "bob",
            "nickname": "Bob",
            "email": "bob@example.com",
            "status": "active"
        })))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    let req = CreateUserRequest {
        username: "bob".into(),
        password: None, // 邀请制创建：无初始密码
        nickname: "Bob".into(),
        email: Some("bob@example.com".into()),
        phone: None,
        avatar: None,
        role_ids: Some(vec!["r-1".into(), "r-2".into()]),
        send_invitation: Some(true),
    };
    let user = client.create_user(&req).await.unwrap();
    assert_eq!(user.id, "u-new");
    assert_eq!(user.username, "bob");
}

#[tokio::test]
async fn create_user_serializes_no_tenant_slug_field() {
    // 服务端 CreateUserRequest 无 tenant_slug；多发的未知字段虽被忽略，
    // 但契约上不应出现（防止调用方误以为它能选租户）。
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/iam/users"))
        .and(header("authorization", "Bearer at-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "u-new", "username": "bob", "nickname": "Bob"
        })))
        .mount(&server)
        .await;
    let client = bearer_client(&server, "at-1");
    let req = CreateUserRequest {
        username: "bob".into(),
        password: Some("secret123".into()),
        nickname: "Bob".into(),
        email: None,
        phone: None,
        avatar: None,
        role_ids: None,
        send_invitation: None,
    };
    let body = serde_json::to_value(&req).unwrap();
    assert!(body.get("tenant_slug").is_none(), "不得再发 tenant_slug");
    assert_eq!(body["password"], "secret123");
    assert!(body.get("role_ids").is_none(), "None 字段必须省略");
    client.create_user(&req).await.unwrap();
}

#[tokio::test]
async fn get_user_returns_user_response() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/iam/users/u-1"))
        .and(header("authorization", "Bearer at-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "u-1",
            "username": "alice",
            "nickname": "Alice",
            "email_verified": false,
            "phone_verified": false
        })))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    let user = client.get_user("u-1").await.unwrap();
    assert_eq!(user.username, "alice");
}

#[tokio::test]
async fn get_user_404_maps_to_not_found_error() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/iam/users/missing"))
        .respond_with(ResponseTemplate::new(404).set_body_string("user not found"))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    match client.get_user("missing").await {
        Err(SdkError::NotFound { .. }) => {}
        other => panic!("expected SdkError::NotFound, got {:?}", other.map(|_| ())),
    }
}

#[tokio::test]
async fn create_user_409_maps_to_conflict_error() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/iam/users"))
        .respond_with(ResponseTemplate::new(409).set_body_string("username exists"))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    let req = CreateUserRequest {
        username: "bob".into(),
        password: Some("secret123".into()),
        nickname: "Bob".into(),
        email: None,
        phone: None,
        avatar: None,
        role_ids: None,
        send_invitation: None,
    };
    match client.create_user(&req).await {
        Err(SdkError::Conflict { .. }) => {}
        other => panic!("expected SdkError::Conflict, got {:?}", other.map(|_| ())),
    }
}

#[tokio::test]
async fn change_password_posts_old_and_new() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/iam/auth/password"))
        .and(header("authorization", "Bearer at-1"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    client.change_password("old", "new").await.unwrap();
}

#[tokio::test]
async fn list_roles_parses_string_data_scope() {
    let server = MockServer::start().await;

    // 服务端 RoleResponse.data_scope 是 String（dto/role.rs）；i32 会解析失败。
    Mock::given(method("GET"))
        .and(path("/v1/iam/roles"))
        .and(query_param("keyword", "admin"))
        .and(query_param("status", "active"))
        .and(header("authorization", "Bearer at-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "id": "r-1",
                "name": "Admin",
                "code": "admin",
                "data_scope": "1",
                "status": "active"
            }],
            "total": 1,
            "page": 1,
            "size": 20
        })))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    let page = client
        .list_roles(&ListRolesQuery::new().keyword("admin").status("active"))
        .await
        .unwrap();
    assert_eq!(page.items[0].code, "admin");
    assert_eq!(page.items[0].data_scope, "1");
}

#[tokio::test]
async fn create_role_posts_i32_data_scope() {
    let server = MockServer::start().await;

    // 请求侧 CreateRoleRequest.data_scope 服务端确为 i32（0..=3）。
    Mock::given(method("POST"))
        .and(path("/v1/iam/roles"))
        .and(header("authorization", "Bearer at-1"))
        .and(body_partial_json(json!({ "data_scope": 1 })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "r-new",
            "name": "Viewer",
            "code": "viewer",
            "data_scope": "1",
            "status": "active"
        })))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    let req = CreateRoleRequest {
        name: "Viewer".into(),
        code: "viewer".into(),
        data_scope: 1,
        description: Some("Read-only".into()),
    };
    let role = client.create_role(&req).await.unwrap();
    assert_eq!(role.code, "viewer");
    assert_eq!(role.data_scope, "1");
}

#[tokio::test]
async fn update_user_uses_put() {
    let server = MockServer::start().await;

    // 服务端只挂 PUT（routes/users.rs：get(get_user).put(update_user).delete(...)）；
    // 旧 SDK 发 POST 会被 axum 拒为 405。
    Mock::given(method("PUT"))
        .and(path("/v1/iam/users/u-1"))
        .and(header("authorization", "Bearer at-1"))
        .and(body_partial_json(json!({ "nickname": "Alice New" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "u-1",
            "username": "alice",
            "nickname": "Alice New",
            "status": "active"
        })))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    let req = UpdateUserRequest {
        nickname: Some("Alice New".into()),
        email: None,
        phone: None,
        avatar: None,
        status: None,
    };
    let user = client.update_user("u-1", &req).await.unwrap();
    assert_eq!(user.nickname, "Alice New");
}

#[tokio::test]
async fn update_role_uses_put() {
    let server = MockServer::start().await;

    // 服务端只挂 PUT（routes/roles.rs）。
    Mock::given(method("PUT"))
        .and(path("/v1/iam/roles/r-1"))
        .and(header("authorization", "Bearer at-1"))
        .and(body_partial_json(
            json!({ "name": "Viewer v2", "data_scope": 2 }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "r-1",
            "name": "Viewer v2",
            "code": "viewer",
            "data_scope": "2",
            "status": "active"
        })))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    let req = UpdateRoleRequest {
        name: Some("Viewer v2".into()),
        description: None,
        data_scope: Some(2),
    };
    let role = client.update_role("r-1", &req).await.unwrap();
    assert_eq!(role.name, "Viewer v2");
    assert_eq!(role.data_scope, "2");
}

#[tokio::test]
async fn list_permissions_sends_required_paging_and_parses_string_category() {
    let server = MockServer::start().await;

    // 服务端 PermissionQuery.page/size 必填（无 default），缺省会 400；
    // 响应 category 是 String。
    Mock::given(method("GET"))
        .and(path("/v1/iam/permissions"))
        .and(query_param("page", "1"))
        .and(query_param("size", "20"))
        .and(header("authorization", "Bearer at-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "id": "p-1",
                "code": "iam:user:read",
                "name": "Read User",
                "category": "1",
                "sort_order": 0,
                "status": "active",
                "resource": "user",
                "action": "read"
            }],
            "total": 1,
            "page": 1,
            "size": 20
        })))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    let list = client
        .list_permissions(&ListPermissionsQuery::new().page(1).size(20))
        .await
        .unwrap();
    assert_eq!(list.items[0].code, "iam:user:read");
    assert_eq!(list.items[0].category, "1");
    assert_eq!(list.items[0].resource.as_deref(), Some("user"));
}

#[tokio::test]
async fn list_users_by_role_hits_v1_route() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/iam/roles/r-1/users"))
        .and(query_param("page", "1"))
        .and(query_param("size", "20"))
        .and(header("authorization", "Bearer at-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "id": "u-9",
                "username": "carol",
                "nickname": "Carol"
            }],
            "total": 1,
            "page": 1,
            "size": 20
        })))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    let page = client.list_users_by_role("r-1", 1, 20).await.unwrap();
    assert_eq!(page.items[0].username, "carol");
}

#[tokio::test]
async fn login_401_maps_to_auth_error() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/iam/auth/login"))
        .respond_with(ResponseTemplate::new(401).set_body_string("invalid credentials"))
        .mount(&server)
        .await;

    let res = IamClient::login(server.uri(), "alice", "wrong").await;
    let err = match res {
        Ok(_) => panic!("expected Auth error, got Ok"),
        Err(e) => e,
    };
    match err {
        SdkError::Auth { status, .. } => assert_eq!(status, 401),
        other => panic!("expected SdkError::Auth, got {:?}", other),
    }
}

// ── logout 401/403 幂等语义（F-01 保留项）──────────────────────────────
// logout 是唯一允许偏离共享状态分类器的调用：401/403 表示"目标会话已不存在
// 或从未有效"——这正是 logout 想要的终态，按幂等成功处理而不是 Auth 错误。
// 见 src/client.rs `logout` 中的注释。以下两个测试锁定该契约。

#[tokio::test]
async fn logout_treats_401_as_idempotent_success() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/iam/auth/logout"))
        .respond_with(ResponseTemplate::new(401).set_body_string("token expired"))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "stale-token");
    client
        .logout()
        .await
        .expect("logout 401 must be idempotent success");
}

#[tokio::test]
async fn logout_treats_403_as_idempotent_success() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/iam/auth/logout"))
        .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "insufficient-token");
    client
        .logout()
        .await
        .expect("logout 403 must be idempotent success");
}

#[tokio::test]
async fn logout_other_statuses_still_classify_normally() {
    // Guard the deviation boundary: only 401/403 are idempotent; e.g. a 500
    // still surfaces as SdkError::Server through the shared classifier.
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/iam/auth/logout"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;

    let client = bearer_client(&server, "at-1");
    match client.logout().await {
        Err(SdkError::Server { status, .. }) => assert_eq!(status, 500),
        other => panic!("expected SdkError::Server, got {:?}", other.map(|_| ())),
    }
}

#[tokio::test]
async fn login_with_tenant_and_refresh_updates_managed_bearer() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/iam/auth/login"))
        .and(wiremock::matchers::body_partial_json(json!({
            "username": "alice",
            "tenant_slug": "acme"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "tok-v1",
            "refresh_token": "rt-v1",
            "token_type": "Bearer",
            "expires_in": 900,
            "user": { "id": "u-1", "username": "alice", "nickname": "Alice", "roles": [], "permissions": [] }
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/iam/auth/refresh"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "tok-v2",
            "refresh_token": "rt-v2",
            "token_type": "Bearer",
            "expires_in": 900,
            "user": { "id": "u-1", "username": "alice", "nickname": "Alice", "roles": [], "permissions": [] }
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/iam/users/u-1"))
        .and(header("authorization", "Bearer tok-v2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "u-1",
            "username": "alice",
            "nickname": "Alice",
            "status": "active",
            "roles": [],
            "created_at": "2026-12-01T00:00:00Z",
            "updated_at": "2026-12-01T00:00:00Z"
        })))
        .mount(&server)
        .await;

    let (client, login) =
        IamClient::login_with_tenant(server.uri(), "alice", "secret", Some("acme".into()))
            .await
            .unwrap();
    assert_eq!(login.access_token, "tok-v1");

    let refreshed = client.refresh(&login.refresh_token).await.unwrap();
    assert_eq!(refreshed.access_token, "tok-v2");

    // Subsequent call MUST automatically carry the rotated `tok-v2` bearer.
    let user = client.get_user("u-1").await.unwrap();
    assert_eq!(user.id, "u-1");
}
