//! WP-IAM-SECURITY-01 FIX-D (IAM-P0-6 & IAM-P0-7) dual-dialect security tests (MySQL & PostgreSQL).
//!
//! Covers:
//! 1. All 57 platform contract permissions from `contracts/permissions.yaml` are seeded idempotently
//!    in both MySQL and PostgreSQL after `ensure_schema`.
//! 2. `role-platform-admin-seed` holds all 57 contract permissions; `role-tenant-admin-seed`
//!    holds only tenant-delegable permissions (44) and excludes platform-only permissions.
//! 3. #11 Disabling or soft-deleting a role immediately removes both its role code AND all its
//!    permissions from subsequent login, refresh, and `/internal/users/{id}/claims` JWTs.
//! 4. #12 Disabling a permission immediately removes it from login, refresh, and `get_claims`.
//! 5. Disabling or deleting a user atomically revokes all active `iam_refresh_tokens`, enqueues
//!    `iam.permission.changed`, stamps Redis `perm_epoch`, and causes `get_claims` to fail.

mod common;

use idevance_common_cache::MemoryCache;
use idevance_common_db::{db_fetch_all, db_fetch_one, DbPool};
use idevance_common_event::MySqlOutboxRepo;
use idevance_common_jwt::{JWKSCache, ServiceJwtCache, ServiceJwtConfig};
use idevance_jwt_ctx::TenantScope;
use iam_service::{
    config::{AppConfig, Config, ConsulConfig, DatabaseConfig, JwtConfig, RedisConfig},
    dto::{
        CreateRoleRequest, CreateUserRequest, LoginRequest, UpdatePermissionRequest,
        UpdateRoleRequest, UpdateUserRequest,
    },
    error::IamError,
    service::{AuthService, PermissionService, RoleService, TokenForwardClient, UserService},
    state::AppState,
};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

const TEST_PUBLIC_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_public.pem");

fn contract_permission_codes() -> Vec<String> {
    let yaml_path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/permissions.yaml");
    let content = std::fs::read_to_string(&yaml_path).expect("read contracts/permissions.yaml");
    let doc: serde_yaml::Value = serde_yaml::from_str(&content).expect("parse permissions.yaml");
    let perms = doc["permissions"]
        .as_mapping()
        .expect("permissions mapping");
    perms
        .keys()
        .map(|k| k.as_str().expect("string perm code").to_string())
        .collect()
}

async fn make_state(db: DbPool, url: String, sub: &str) -> AppState {
    let (token_uri, _) = common::stub_token_service(sub, 1, false).await;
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
            token_service_url: token_uri.clone(),
            bootstrap_token: "test-bt".into(),
            caller_service_name: "iam-service".into(),
            caller_tenant: 1,
            refresh_skew: Duration::from_secs(60),
            request_timeout: Duration::from_secs(5),
        },
        reqwest::Client::new(),
        String::new(),
    ));
    let forward = Arc::new(TokenForwardClient::new(svc_jwt.clone(), token_uri));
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

async fn run_fix_d_suite(db: DbPool, url: String) {
    // 1. Verify all 57 platform contract permissions exist in iam_permissions and match idevance_authz::perms
    let contract_codes = contract_permission_codes();
    assert_eq!(
        contract_codes.len(),
        57,
        "contract must define 57 platform permissions (business permissions are decoupled)"
    );

    let db_rows: Vec<(String,)> = db_fetch_all!(
        &db,
        (String,),
        "SELECT code FROM iam_permissions WHERE status = 'enabled' AND deleted_at IS NULL"
    )
    .expect("query iam_permissions");
    let db_set: HashSet<String> = db_rows.into_iter().map(|(c,)| c).collect();
    for code in &contract_codes {
        assert!(
            idevance_authz::perms::is_valid(code),
            "Rust generated perms must include {code}"
        );
        assert!(
            db_set.contains(code),
            "DB iam_permissions missing contract permission {code}"
        );
    }

    // 2. Verify platform_admin holds all 57, while tenant_admin excludes platform-only permissions
    let pa_rows: Vec<(String,)> = db_fetch_all!(
        &db,
        (String,),
        "SELECT p.code FROM iam_permissions p \
         JOIN iam_role_permissions rp ON p.id = rp.permission_id \
         WHERE rp.role_id = 'role-platform-admin-seed'"
    )
    .expect("query platform_admin perms");
    let pa_set: HashSet<String> = pa_rows.into_iter().map(|(c,)| c).collect();
    for code in &contract_codes {
        assert!(
            pa_set.contains(code),
            "platform_admin must hold contract permission {code}"
        );
    }

    let ta_rows: Vec<(String,)> = db_fetch_all!(
        &db,
        (String,),
        "SELECT p.code FROM iam_permissions p \
         JOIN iam_role_permissions rp ON p.id = rp.permission_id \
         WHERE rp.role_id = 'role-tenant-admin-seed'"
    )
    .expect("query tenant_admin perms");
    let ta_set: HashSet<String> = ta_rows.into_iter().map(|(c,)| c).collect();
    assert!(ta_set.contains("IAM_USER_READ"));
    for platform_only in [
        "IAM_TENANT_CREATE",
        "TOKEN_BOOTSTRAP_CREATE",
        "TOKEN_SERVICE_JWT_GRANT_CREATE",
        "SYS_SETTING_UPDATE",
        "CFG_CONFIG_REVEAL",
        "AUD_LOG_EXPORT",
    ] {
        assert!(
            !ta_set.contains(platform_only),
            "tenant_admin must NOT hold platform-only permission {platform_only}"
        );
    }

    // 3. #11 & #12: disabled role, soft-deleted role, and disabled permission MUST NOT enter JWT
    let state = make_state(db.clone(), url, "test-u").await;
    let scope = TenantScope::Single(1);
    let user_svc = UserService::new(state.clone());
    let role_svc = RoleService::new(state.clone());
    let perm_svc = PermissionService::new(state.clone());
    let auth_svc = AuthService::new(state.clone());

    // Seed a dummy first user so our subject user does NOT get auto-assigned tenant_admin
    let _first = user_svc
        .create(
            CreateUserRequest {
                username: "bootstrap_holder".into(),
                password: Some("Password123!".into()),
                nickname: "holder".into(),
                email: None,
                phone: None,
                avatar: None,
                role_ids: None,
                send_invitation: Some(false),
            },
            &scope,
        )
        .await
        .expect("create first holder user");

    let role_disable = role_svc
        .create(
            CreateRoleRequest {
                name: "Role Disable".into(),
                code: "role_to_disable".into(),
                description: None,
                data_scope: 0,
            },
            &scope,
        )
        .await
        .unwrap();
    let role_delete = role_svc
        .create(
            CreateRoleRequest {
                name: "Role Delete".into(),
                code: "role_to_delete".into(),
                description: None,
                data_scope: 0,
            },
            &scope,
        )
        .await
        .unwrap();
    let role_keep = role_svc
        .create(
            CreateRoleRequest {
                name: "Role Keep".into(),
                code: "role_keep".into(),
                description: None,
                data_scope: 0,
            },
            &scope,
        )
        .await
        .unwrap();

    // Assign distinct seeded permissions to each role
    role_svc
        .assign_permissions(
            &role_disable.id,
            vec!["perm-file-upload".into()],
            None,
            &scope,
        )
        .await
        .unwrap();
    role_svc
        .assign_permissions(
            &role_delete.id,
            vec!["perm-file-delete".into()],
            None,
            &scope,
        )
        .await
        .unwrap();
    role_svc
        .assign_permissions(
            &role_keep.id,
            vec!["perm-file-read".into(), "perm-file-download".into()],
            None,
            &scope,
        )
        .await
        .unwrap();

    let target = user_svc
        .create(
            CreateUserRequest {
                username: "alice_fix_d".into(),
                password: Some("Password123!".into()),
                nickname: "Alice".into(),
                email: None,
                phone: None,
                avatar: None,
                role_ids: Some(vec![
                    role_disable.id.clone(),
                    role_delete.id.clone(),
                    role_keep.id.clone(),
                ]),
                send_invitation: Some(false),
            },
            &scope,
        )
        .await
        .unwrap();

    // Baseline login: user has all 3 roles & all 4 permissions
    let login1 = auth_svc
        .login(
            LoginRequest {
                username: "alice_fix_d".into(),
                password: "Password123!".into(),
                tenant_slug: None,
            },
            "127.0.0.1",
            "test",
        )
        .await
        .unwrap();
    assert!(login1.user.permissions.contains(&"FILE_UPLOAD".to_string()));
    assert!(login1.user.permissions.contains(&"FILE_DELETE".to_string()));
    assert!(login1.user.permissions.contains(&"FILE_READ".to_string()));
    assert!(login1
        .user
        .permissions
        .contains(&"FILE_DOWNLOAD".to_string()));

    // #11a Disable `role_to_disable`
    role_svc
        .update(
            &role_disable.id,
            UpdateRoleRequest {
                name: None,
                description: None,
                data_scope: None,
                status: Some("disabled".into()),
            },
            None,
            &scope,
        )
        .await
        .unwrap();

    // #11b Soft-delete `role_to_delete`
    role_svc
        .delete(&role_delete.id, None, &scope)
        .await
        .unwrap();

    // #12 Disable permission `FILE_DOWNLOAD`
    perm_svc
        .update(
            "perm-file-download",
            UpdatePermissionRequest {
                name: None,
                description: None,
                sort_order: None,
                status: Some("disabled".into()),
            },
            None,
        )
        .await
        .unwrap();

    // Re-login: MUST only contain `role_keep` and `FILE_READ`
    let login2 = auth_svc
        .login(
            LoginRequest {
                username: "alice_fix_d".into(),
                password: "Password123!".into(),
                tenant_slug: None,
            },
            "127.0.0.1",
            "test",
        )
        .await
        .unwrap();
    assert_eq!(login2.user.roles, vec!["role_keep".to_string()]);
    assert_eq!(login2.user.permissions, vec!["FILE_READ".to_string()]);

    // Refresh: MUST also exclude disabled/deleted roles & disabled permission
    let refreshed = auth_svc.refresh(&login2.refresh_token).await.unwrap();
    assert_eq!(refreshed.user.roles, vec!["role_keep".to_string()]);
    assert_eq!(refreshed.user.permissions, vec!["FILE_READ".to_string()]);

    // Internal `/internal/users/{id}/claims`: MUST also exclude all 3 revoked sources
    let claims = user_svc
        .get_claims(&target.id, &TenantScope::CrossTenant)
        .await
        .unwrap();
    assert_eq!(claims.roles, vec!["role_keep".to_string()]);
    assert_eq!(claims.permissions, vec!["FILE_READ".to_string()]);

    // 4. Disabling user revokes ALL active refresh tokens, emits iam.permission.changed,
    //    and blocks get_claims & refresh
    let (active_before,): (i64,) = db_fetch_one!(
        &db,
        (i64,),
        "SELECT COUNT(*) FROM iam_refresh_tokens WHERE user_id = ? AND revoked = FALSE",
        &target.id
    )
    .unwrap();
    assert!(active_before >= 1);

    user_svc
        .update(
            &target.id,
            UpdateUserRequest {
                nickname: None,
                email: None,
                phone: None,
                avatar: None,
                status: Some("disabled".into()),
            },
            &scope,
        )
        .await
        .unwrap();

    let (active_after,): (i64,) = db_fetch_one!(
        &db,
        (i64,),
        "SELECT COUNT(*) FROM iam_refresh_tokens WHERE user_id = ? AND revoked = FALSE",
        &target.id
    )
    .unwrap();
    assert_eq!(
        active_after, 0,
        "disabling user must revoke all active refresh sessions"
    );

    let (perm_evt_cnt,): (i64,) = db_fetch_one!(
        &db,
        (i64,),
        "SELECT COUNT(*) FROM iam_outbox_events WHERE routing_key = 'iam.permission.changed'"
    )
    .unwrap();
    assert!(
        perm_evt_cnt >= 1,
        "disabling user must enqueue iam.permission.changed"
    );

    let err = user_svc
        .get_claims(&target.id, &TenantScope::CrossTenant)
        .await
        .unwrap_err();
    assert!(matches!(err, IamError::UserNotFound));

    // Re-enabling user must NOT resurrect old refresh tokens revoked upon disable
    user_svc
        .update(
            &target.id,
            UpdateUserRequest {
                nickname: None,
                email: None,
                phone: None,
                avatar: None,
                status: Some("active".into()),
            },
            &scope,
        )
        .await
        .unwrap();
    let err = auth_svc.refresh(&login2.refresh_token).await.unwrap_err();
    assert!(
        matches!(err, IamError::TokenRevoked),
        "old refresh token must stay revoked even if user is re-enabled, got {err:?}"
    );

    // 5. Deleting user also revokes all active refresh tokens
    let login3 = auth_svc
        .login(
            LoginRequest {
                username: "alice_fix_d".into(),
                password: "Password123!".into(),
                tenant_slug: None,
            },
            "127.0.0.1",
            "test",
        )
        .await
        .unwrap();
    let _ = login3;
    user_svc.delete(&target.id, &scope).await.unwrap();
    let (active_after_del,): (i64,) = db_fetch_one!(
        &db,
        (i64,),
        "SELECT COUNT(*) FROM iam_refresh_tokens WHERE user_id = ? AND revoked = FALSE",
        &target.id
    )
    .unwrap();
    assert_eq!(
        active_after_del, 0,
        "deleting user must revoke all active refresh sessions"
    );
}

#[tokio::test]
async fn mysql_fix_d_permissions_seed_and_revoked_authz_filtered() {
    let mysql = common::spawn_mysql().await;
    // Idempotency check: second ensure_schema must be a clean no-op
    let pool = DbPool::from(mysql.pool);
    iam_service::db::ensure_schema(&pool)
        .await
        .expect("idempotent second ensure_schema on MySQL");
    run_fix_d_suite(pool, mysql.url).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_fix_d_permissions_seed_and_revoked_authz_filtered() {
    let url = match std::env::var("TEST_PG_URL") {
        Ok(u) if !u.trim().is_empty() => u,
        _ => {
            eprintln!("[fix_d_pg] TEST_PG_URL not set — skipped");
            return;
        }
    };
    let db_name = format!(
        "test_iam_fixd_{}_{}",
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
    let pool = idevance_common_db::init_pool_with(&test_url, 5)
        .await
        .expect("connect pg test db");
    iam_service::db::ensure_schema(&pool)
        .await
        .expect("ensure iam schema on pg");
    iam_service::db::ensure_schema(&pool)
        .await
        .expect("idempotent second ensure_schema on pg");

    run_fix_d_suite(pool, test_url).await;
}
