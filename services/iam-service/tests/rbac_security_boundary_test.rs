//! WP-IAM-SECURITY-01 FIX-A negative security integration tests (MySQL & PostgreSQL).
//!
//! Covers:
//! 1. Unauthenticated tenant creation rejected (401)
//! 2. Non-platform admin tenant creation rejected (403); platform admin succeeds (201)
//!    and new tenant's `tenant_admin` excludes platform-only permissions
//! 3. Low-privilege user blocked (403) on all IAM management routes; anonymous blocked (401)
//!    on GET /iam/permissions*
//! 4. Ordinary user / tenant admin creating reserved role (`platform_admin` / `tenant_admin`)
//!    rejected (403)
//! 5. Tenant admin assigning platform-only permission to a role rejected (403);
//!    writing global `iam_permissions` rejected (403)
//! 6. Cross-tenant role mutation, user creation with foreign role_ids (`role-platform-admin-seed`),
//!    and cross-tenant org_unit user/parent assignment rejected
//! 7. Reserved roles (`platform_admin` / `tenant_admin`) cannot be disabled or deleted (403)

mod common;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use digua_common_cache::MemoryCache;
use digua_common_db::{db_execute, db_fetch_all, DbPool};
use digua_common_event::MySqlOutboxRepo;
use digua_common_jwt::{sign_token, JWKSCache, ServiceJwtCache, ServiceJwtConfig};
use iam_service::{
    config::{AppConfig, Config, ConsulConfig, DatabaseConfig, JwtConfig, RedisConfig},
    dto::{CreateRoleRequest, CreateTenantRequest, CreateUserRequest, UpdateOrgUnitRequest},
    error::IamError,
    routes::build_router,
    service::{OrgService, RoleService, TenantService, TokenForwardClient, UserService},
    state::AppState,
};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const TEST_PRIVATE_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_private.pem");
const TEST_PUBLIC_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_public.pem");

fn make_state(db: DbPool, url: String) -> AppState {
    let config = Config {
        smtp: Default::default(),
        public: Default::default(),
        app: AppConfig {
            name: "iam-service".into(),
            host: "0.0.0.0".into(),
            port: 8081,
        },
        database: DatabaseConfig {
            url,
            max_connections: 5,
            min_connections: 1,
        },
        redis: RedisConfig {
            url: "redis://127.0.0.1:0".into(),
            ttl_sec: 86400,
            prefix: "superpowers:".into(),
        },
        jwt: JwtConfig {
            private_key_path: "/dev/null".into(),
            public_key_path: "/dev/null".into(),
            access_token_ttl_minutes: 15,
            refresh_token_ttl_days: 7,
        },
        consul: ConsulConfig {
            host: "consul".into(),
            port: 8500,
            service_name: "iam-service".into(),
        },
    };
    let outbox_repo = Arc::new(MySqlOutboxRepo::new(db.clone()));
    let jwks = Arc::new(JWKSCache::from_pem(TEST_PUBLIC_PEM).expect("public pem"));
    let svc_jwt = Arc::new(ServiceJwtCache::new(
        ServiceJwtConfig {
            token_service_url: "http://placeholder".into(),
            bootstrap_token: "test-bt".into(),
            caller_service_name: "iam-service".into(),
            caller_tenant: 1,
            refresh_skew: Duration::from_secs(60),
            request_timeout: Duration::from_secs(5),
        },
        reqwest::Client::new(),
        String::new(),
    ));
    let forward = Arc::new(TokenForwardClient::new(
        svc_jwt.clone(),
        "http://placeholder".into(),
    ));
    AppState::new(
        db,
        MemoryCache::new(1024),
        config,
        None,
        outbox_repo,
        jwks,
        svc_jwt,
        forward,
    )
}

fn sign_user_jwt(
    user_id: &str,
    tenant_id: i64,
    cross_tenant: bool,
    roles: &[&str],
    permissions: &[&str],
) -> String {
    let now = chrono::Utc::now().timestamp();
    let claims = json!({
        "iss": "superpowers-token-service",
        "sub": user_id,
        "username": user_id,
        "tid": tenant_id,
        "ct": cross_tenant,
        "roles": roles,
        "permissions": permissions,
        "scope": "access",
        "jti": uuid::Uuid::new_v4().to_string(),
        "iat": now,
        "exp": now + 3600,
    });
    sign_token(TEST_PRIVATE_PEM, &claims, Duration::from_secs(3600)).expect("sign jwt")
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<serde_json::Value>,
) -> StatusCode {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("Authorization", format!("Bearer {tok}"));
    }
    let req = if let Some(v) = body {
        builder
            .header("Content-Type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    app.clone().oneshot(req).await.unwrap().status()
}

async fn seed_mixed_permissions(db: &DbPool) {
    let rows = [
        ("perm-user-read", "IAM_USER_READ", "user", "read"),
        ("perm-role-create", "IAM_ROLE_CREATE", "role", "create"),
        (
            "perm-tenant-create",
            "IAM_TENANT_CREATE",
            "tenant",
            "create",
        ),
        ("perm-token-bt", "TOKEN_BOOTSTRAP_CREATE", "token", "create"),
        ("perm-sys-update", "SYS_SETTING_UPDATE", "sys", "update"),
        ("perm-cfg-reveal", "CFG_CONFIG_REVEAL", "cfg", "reveal"),
        ("perm-aud-export", "AUD_LOG_EXPORT", "aud", "export"),
    ];
    for (id, code, res, act) in rows {
        db_execute!(
            db,
            "INSERT INTO iam_permissions (id, name, code, category, resource, action, status, created_at, updated_at) \
             VALUES (?, ?, ?, 'api', ?, ?, 'enabled', NOW(), NOW())",
            id,
            code,
            code,
            res,
            act
        )
        .expect("seed permission");
    }
}

async fn run_security_boundary_suite(db: DbPool, url: String) {
    seed_mixed_permissions(&db).await;
    let state = make_state(db.clone(), url);
    let app = build_router(state.clone());

    // 1. Unauthenticated tenant creation -> 401
    let status = send_json(
        &app,
        Method::POST,
        "/iam/tenants",
        None,
        Some(json!({
            "tenant_slug": "anon-evil",
            "display_name": "Anon Evil",
            "admin_username": "evil",
            "admin_password": "Password123!"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "anonymous POST /iam/tenants must be 401"
    );

    // 2. Non-platform tenant admin (even with IAM_TENANT_CREATE + forged ct=true on tenant 2) -> 403
    let fake_platform_tok = sign_user_jwt(
        "evil-t2",
        2,
        true,
        &["platform_admin"],
        &["IAM_TENANT_CREATE"],
    );
    let status = send_json(
        &app,
        Method::POST,
        "/iam/tenants",
        Some(&fake_platform_tok),
        Some(json!({
            "tenant_slug": "forged-evil",
            "display_name": "Forged Evil",
            "admin_username": "evil",
            "admin_password": "Password123!"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "tenant 2 caller must not create tenants"
    );

    // 3. Trusted platform admin creates two tenants -> 201, and new tenant_admin excludes platform-only perms
    let platform_tok = sign_user_jwt(
        "platform-root",
        1,
        true,
        &["platform_admin"],
        &[
            "IAM_TENANT_CREATE",
            "IAM_USER_CREATE",
            "IAM_ROLE_CREATE",
            "IAM_PERM_ASSIGN",
            "IAM_PERM_READ",
        ],
    );
    let status = send_json(
        &app,
        Method::POST,
        "/iam/tenants",
        Some(&platform_tok),
        Some(json!({
            "tenant_slug": "tenant-alpha",
            "display_name": "Alpha",
            "admin_username": "alpha_admin",
            "admin_password": "Password123!"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let tenant_svc = TenantService::new(state.clone());
    let beta = tenant_svc
        .register(CreateTenantRequest {
            tenant_slug: "tenant-beta".into(),
            display_name: "Beta".into(),
            admin_username: "beta_admin".into(),
            admin_password: "Password123!".into(),
            admin_email: None,
        })
        .await
        .expect("register beta");

    // Verify beta's tenant_admin received ONLY tenant-delegable permissions (no TOKEN_*, IAM_TENANT_*, SYS_*, CFG_CONFIG_REVEAL, AUD_LOG_EXPORT)
    let beta_perms: Vec<(String,)> = db_fetch_all!(
        &db,
        (String,),
        "SELECT p.code FROM iam_permissions p \
         JOIN iam_role_permissions rp ON p.id = rp.permission_id \
         JOIN iam_roles r ON r.id = rp.role_id \
         WHERE r.tenant_id = ? AND r.code = 'tenant_admin'",
        beta.tenant_id
    )
    .expect("query beta tenant_admin perms");
    let beta_codes: Vec<&str> = beta_perms.iter().map(|(c,)| c.as_str()).collect();
    assert!(
        beta_codes.contains(&"IAM_USER_READ"),
        "tenant_admin should get tenant perms"
    );
    for forbidden in [
        "IAM_TENANT_CREATE",
        "TOKEN_BOOTSTRAP_CREATE",
        "SYS_SETTING_UPDATE",
        "CFG_CONFIG_REVEAL",
        "AUD_LOG_EXPORT",
    ] {
        assert!(
            !beta_codes.contains(&forbidden),
            "tenant_admin must NOT receive platform-only permission {forbidden}"
        );
    }

    // 4. Anonymous GET /iam/permissions* -> 401; low-privilege user -> 403 on all management endpoints
    assert_eq!(
        send_json(&app, Method::GET, "/iam/permissions", None, None).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send_json(
            &app,
            Method::GET,
            "/iam/permissions/perm-user-read",
            None,
            None
        )
        .await,
        StatusCode::UNAUTHORIZED
    );

    let zero_perm_tok = sign_user_jwt("low-user", beta.tenant_id, false, &[], &[]);
    let mgmt_calls: Vec<(Method, &str, Option<serde_json::Value>)> = vec![
        (Method::GET, "/iam/users?page=1&size=10", None),
        (Method::GET, "/iam/users/simple?page=1&size=10", None),
        (
            Method::POST,
            "/iam/users",
            Some(json!({"username": "x", "password": "Password123!", "nickname": "x"})),
        ),
        (Method::GET, "/iam/users/nonexistent", None),
        (
            Method::PUT,
            "/iam/users/nonexistent",
            Some(json!({"nickname": "x"})),
        ),
        (Method::DELETE, "/iam/users/nonexistent", None),
        (Method::GET, "/iam/roles?page=1&size=10", None),
        (
            Method::POST,
            "/iam/roles",
            Some(json!({"name": "r", "code": "custom_r", "data_scope": 0})),
        ),
        (Method::GET, "/iam/roles/nonexistent", None),
        (
            Method::PUT,
            "/iam/roles/nonexistent",
            Some(json!({"name": "x"})),
        ),
        (Method::DELETE, "/iam/roles/nonexistent", None),
        (
            Method::PUT,
            "/iam/roles/nonexistent/permissions",
            Some(json!({"permission_ids": []})),
        ),
        (
            Method::GET,
            "/iam/roles/nonexistent/users?page=1&size=10",
            None,
        ),
        (
            Method::PUT,
            "/iam/users/nonexistent/roles",
            Some(json!({"role_ids": []})),
        ),
        (Method::GET, "/iam/permissions?page=1&size=10", None),
        (Method::GET, "/iam/permissions/perm-user-read", None),
        (
            Method::POST,
            "/iam/permissions",
            Some(
                json!({"name": "p", "code": "CUSTOM_P", "category": 1, "resource": "x", "action": "read"}),
            ),
        ),
        (
            Method::PUT,
            "/iam/permissions/perm-user-read",
            Some(json!({"name": "x"})),
        ),
        (Method::DELETE, "/iam/permissions/perm-user-read", None),
        (Method::GET, "/iam/org-units", None),
        (
            Method::POST,
            "/iam/org-units",
            Some(json!({"name": "d", "code": "d1"})),
        ),
        (Method::GET, "/iam/org-units/nonexistent", None),
        (
            Method::PUT,
            "/iam/org-units/nonexistent",
            Some(json!({"name": "d"})),
        ),
        (Method::DELETE, "/iam/org-units/nonexistent", None),
        (
            Method::PUT,
            "/iam/org-units/nonexistent/users",
            Some(json!({"user_ids": []})),
        ),
    ];
    for (method, uri, body) in mgmt_calls {
        let st = send_json(&app, method.clone(), uri, Some(&zero_perm_tok), body).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "zero-perm user must get 403 on {method} {uri}"
        );
    }

    // 5. Tenant admin trying to create reserved roles (platform_admin / Platform_Admin / tenant_admin) -> 403
    let beta_admin_tok = sign_user_jwt(
        &beta.admin_user_id,
        beta.tenant_id,
        false,
        &["tenant_admin"],
        &[
            "IAM_USER_CREATE",
            "IAM_USER_READ",
            "IAM_ROLE_CREATE",
            "IAM_ROLE_READ",
            "IAM_ROLE_UPDATE",
            "IAM_ROLE_DELETE",
            "IAM_PERM_READ",
            "IAM_PERM_ASSIGN",
            "IAM_ORG_CREATE",
            "IAM_ORG_UPDATE",
        ],
    );
    for reserved in ["platform_admin", "Platform_Admin", " tenant_admin "] {
        let st = send_json(
            &app,
            Method::POST,
            "/iam/roles",
            Some(&beta_admin_tok),
            Some(json!({"name": "Fake", "code": reserved, "data_scope": 3})),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "creating reserved role '{reserved}' must be 403"
        );
    }

    // 6. Tenant admin assigning platform-only permission to own role -> 403; writing global iam_permissions -> 403
    let role_svc = RoleService::new(state.clone());
    let beta_scope = digua_jwt_ctx::TenantScope::Single(beta.tenant_id);
    let beta_role = role_svc
        .create(
            CreateRoleRequest {
                name: "Beta Ops".into(),
                code: "beta_ops".into(),
                description: None,
                data_scope: 0,
            },
            &beta_scope,
        )
        .await
        .expect("create normal role");

    let st = send_json(
        &app,
        Method::PUT,
        &format!("/iam/roles/{}/permissions", beta_role.id),
        Some(&beta_admin_tok),
        Some(json!({"permission_ids": ["perm-token-bt"]})),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "tenant admin must not assign platform-only permission TOKEN_BOOTSTRAP_CREATE"
    );

    let st = send_json(
        &app,
        Method::POST,
        "/iam/permissions",
        Some(&beta_admin_tok),
        Some(json!({"name": "Fake", "code": "TOKEN_FAKE_WRITE", "category": 1, "resource": "t", "action": "w"})),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "tenant admin must not write global iam_permissions table"
    );

    // 7. Reserved role cannot be disabled or deleted -> 403
    let (beta_ta_role_id,): (String,) = digua_common_db::db_fetch_one!(
        &db,
        (String,),
        "SELECT id FROM iam_roles WHERE tenant_id = ? AND code = 'tenant_admin'",
        beta.tenant_id
    )
    .expect("find beta tenant_admin role");
    assert_eq!(
        send_json(
            &app,
            Method::PUT,
            &format!("/iam/roles/{beta_ta_role_id}"),
            Some(&beta_admin_tok),
            Some(json!({"status": "disabled"})),
        )
        .await,
        StatusCode::FORBIDDEN,
        "disabling reserved tenant_admin role must be 403"
    );
    assert_eq!(
        send_json(
            &app,
            Method::DELETE,
            &format!("/iam/roles/{beta_ta_role_id}"),
            Some(&beta_admin_tok),
            None,
        )
        .await,
        StatusCode::FORBIDDEN,
        "deleting reserved tenant_admin role must be 403"
    );

    // 8. Cross-tenant attacks rejected:
    // 8a. Tenant beta admin tries to update tenant 1's role -> 404
    let t1_role = role_svc
        .create(
            CreateRoleRequest {
                name: "T1 Role".into(),
                code: "t1_custom".into(),
                description: None,
                data_scope: 0,
            },
            &digua_jwt_ctx::TenantScope::Single(1),
        )
        .await
        .expect("create t1 role");
    assert_eq!(
        send_json(
            &app,
            Method::PUT,
            &format!("/iam/roles/{}", t1_role.id),
            Some(&beta_admin_tok),
            Some(json!({"name": "Hijacked"})),
        )
        .await,
        StatusCode::NOT_FOUND,
        "cross-tenant role mutation must fail"
    );

    // 8b. UserService::create with foreign `role-platform-admin-seed` -> InvalidRoleIds (400)
    let user_svc = UserService::new(state.clone());
    let err = user_svc
        .create(
            CreateUserRequest {
                username: "cross_bind".into(),
                password: Some("Password123!".into()),
                nickname: "test-user".into(),
                email: None,
                phone: None,
                avatar: None,
                role_ids: Some(vec!["role-platform-admin-seed".into()]),
                send_invitation: Some(false),
            },
            &beta_scope,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, IamError::InvalidRoleIds(_)),
        "binding foreign role-platform-admin-seed on user create must fail, got {err:?}"
    );

    // 8c. Tenant 1 non-platform caller trying to assign role-platform-admin-seed -> PermissionDenied
    let err = user_svc
        .create(
            CreateUserRequest {
                username: "t1_elevate".into(),
                password: Some("Password123!".into()),
                nickname: "test-user".into(),
                email: None,
                phone: None,
                avatar: None,
                role_ids: Some(vec!["role-platform-admin-seed".into()]),
                send_invitation: Some(false),
            },
            &digua_jwt_ctx::TenantScope::Single(1),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, IamError::PermissionDenied),
        "non-CrossTenant caller must not bind platform_admin on user create, got {err:?}"
    );

    // 8d. Cross-tenant OrgService::assign_users & OrgService::update(parent_id) rejected
    let org_svc = OrgService::new(state.clone());
    let t1_org = org_svc
        .create(
            iam_service::dto::CreateOrgUnitRequest {
                parent_id: None,
                name: "T1 Dept".into(),
                code: "t1_dept".into(),
                sort_order: Some(1),
            },
            &digua_jwt_ctx::TenantScope::Single(1),
        )
        .await
        .expect("t1 org");
    let beta_org = org_svc
        .create(
            iam_service::dto::CreateOrgUnitRequest {
                parent_id: None,
                name: "Beta Dept".into(),
                code: "beta_dept".into(),
                sort_order: Some(1),
            },
            &beta_scope,
        )
        .await
        .expect("beta org");

    let err = org_svc
        .assign_users(
            &t1_org.id,
            iam_service::dto::AssignUsersRequest {
                user_ids: vec![beta.admin_user_id.clone()],
            },
            &digua_jwt_ctx::TenantScope::Single(1),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, IamError::UserNotFound),
        "assigning foreign tenant user to org unit must fail, got {err:?}"
    );

    let err = org_svc
        .update(
            &beta_org.id,
            UpdateOrgUnitRequest {
                parent_id: Some(t1_org.id.clone()),
                name: None,
                code: None,
                sort_order: None,
                status: None,
            },
            &beta_scope,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, IamError::OrgUnitNotFound),
        "reparenting org unit to foreign tenant parent_id must fail, got {err:?}"
    );
}

#[tokio::test]
async fn mysql_fix_a_rbac_and_tenant_boundaries() {
    let mysql = common::spawn_mysql().await;
    run_security_boundary_suite(DbPool::from(mysql.pool), mysql.url).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_fix_a_rbac_and_tenant_boundaries() {
    let url = match std::env::var("TEST_PG_URL") {
        Ok(u) if !u.trim().is_empty() => u,
        _ => {
            eprintln!("[fix_a_pg] TEST_PG_URL not set — skipped");
            return;
        }
    };
    let db_name = format!(
        "test_iam_fixa_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let admin = sqlx::PgPool::connect(&url).await.expect("connect pg admin");
    sqlx::query(&format!("CREATE DATABASE \"{db_name}\""))
        .execute(&admin)
        .await
        .expect("create pg test db");
    admin.close().await;

    let (base, _) = url.rsplit_once('/').expect("TEST_PG_URL /db");
    let test_url = format!("{base}/{db_name}");
    let pool = digua_common_db::init_pool_with(&test_url, 5)
        .await
        .expect("connect pg test db");
    iam_service::db::ensure_schema(&pool)
        .await
        .expect("ensure iam schema on pg");

    run_security_boundary_suite(pool, test_url).await;
}
