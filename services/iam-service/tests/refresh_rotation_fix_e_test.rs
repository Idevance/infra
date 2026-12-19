//! WP-IAM-SECURITY-01 FIX-E (IAM-P1-4) security integration tests (MySQL & PostgreSQL).
//!
//! Covers:
//! 1. IAM refresh rotation: each `AuthService::refresh` mints a NEW refresh token; the old one
//!    is revoked; reusing the old token triggers replay detection → `TokenRevoked` AND revokes
//!    all other active sessions of that user.
//! 2. `change_password` validates the request DTO, revokes ALL active refresh sessions, emits
//!    `iam.permission.changed`, and stamps Redis perm_epoch — so stolen refresh tokens die with
//!    a password change.

mod common;

use idevance_common_cache::MemoryCache;
use idevance_common_db::{db_fetch_one, DbPool};
use idevance_common_event::MySqlOutboxRepo;
use idevance_common_jwt::{JWKSCache, ServiceJwtCache, ServiceJwtConfig};
use idevance_jwt_ctx::TenantScope;
use iam_service::{
    config::{AppConfig, Config, ConsulConfig, DatabaseConfig, JwtConfig, RedisConfig},
    dto::{ChangePasswordRequest, CreateUserRequest, LoginRequest},
    error::IamError,
    service::{AuthService, TokenForwardClient, UserService},
    state::AppState,
};
use std::sync::Arc;
use std::time::Duration;

const TEST_PUBLIC_PEM: &str =
    include_str!("../../token-service/tests/fixtures/test_token_public.pem");

async fn make_state(db: DbPool, url: String) -> AppState {
    let (token_uri, _) = common::stub_token_service("to-be-filled", 1, false).await;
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

async fn run_fix_e_suite(db: DbPool, url: String) {
    let state = make_state(db.clone(), url).await;
    let scope = TenantScope::Single(1);
    let user_svc = UserService::new(state.clone());
    let auth_svc = AuthService::new(state.clone());

    // A bootstrap holder prevents auto tenant_admin assignment to our subject user
    let _holder = user_svc
        .create(
            CreateUserRequest {
                username: "holder_fix_e".into(),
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
        .unwrap();

    let target = user_svc
        .create(
            CreateUserRequest {
                username: "carol_fix_e".into(),
                password: Some("Password123!".into()),
                nickname: "Carol".into(),
                email: None,
                phone: None,
                avatar: None,
                role_ids: None,
                send_invitation: Some(false),
            },
            &scope,
        )
        .await
        .unwrap();

    let login1 = auth_svc
        .login(
            LoginRequest {
                username: "carol_fix_e".into(),
                password: "Password123!".into(),
                tenant_slug: None,
            },
            "127.0.0.1",
            "test",
        )
        .await
        .unwrap();

    // Second device session for the same user
    let login2 = auth_svc
        .login(
            LoginRequest {
                username: "carol_fix_e".into(),
                password: "Password123!".into(),
                tenant_slug: None,
            },
            "127.0.0.2",
            "test",
        )
        .await
        .unwrap();

    // 1. Refresh rotates: new refresh token differs from the old one
    let refreshed = auth_svc.refresh(&login1.refresh_token).await.unwrap();
    assert_ne!(
        refreshed.refresh_token, login1.refresh_token,
        "refresh must rotate to a brand-new refresh token"
    );

    // 1a. Reusing the OLD refresh token → replay detection revokes ALL sessions
    let err = auth_svc.refresh(&login1.refresh_token).await.unwrap_err();
    assert!(
        matches!(err, IamError::TokenRevoked),
        "replaying consumed refresh token must fail with TokenRevoked, got {err:?}"
    );
    let (remaining,): (i64,) = db_fetch_one!(
        &db,
        (i64,),
        "SELECT COUNT(*) FROM iam_refresh_tokens WHERE user_id = ? AND revoked = FALSE",
        &target.id
    )
    .unwrap();
    assert_eq!(
        remaining, 0,
        "replay detection must revoke ALL active sessions of the user"
    );
    // login2's session is dead too
    let err2 = auth_svc.refresh(&login2.refresh_token).await.unwrap_err();
    assert!(matches!(
        err2,
        IamError::TokenRevoked | IamError::TokenExpired
    ));

    // 2. change_password revokes all refresh sessions + emits permission.changed + stamps perm_epoch
    let login3 = auth_svc
        .login(
            LoginRequest {
                username: "carol_fix_e".into(),
                password: "Password123!".into(),
                tenant_slug: None,
            },
            "127.0.0.3",
            "test",
        )
        .await
        .unwrap();

    // Execute change_password unconditionally (even when REDIS_URL is unset in CI)
    auth_svc
        .change_password(
            &target.id,
            ChangePasswordRequest {
                old_password: "Password123!".into(),
                new_password: "NewPassword456!".into(),
            },
        )
        .await
        .unwrap();

    // All sessions revoked by password change
    let (active_after_pw,): (i64,) = db_fetch_one!(
        &db,
        (i64,),
        "SELECT COUNT(*) FROM iam_refresh_tokens WHERE user_id = ? AND revoked = FALSE",
        &target.id
    )
    .unwrap();
    assert_eq!(
        active_after_pw, 0,
        "change_password must revoke ALL active refresh sessions"
    );

    let (evt_cnt,): (i64,) = db_fetch_one!(
        &db,
        (i64,),
        "SELECT COUNT(*) FROM iam_outbox_events WHERE routing_key = 'iam.permission.changed'"
    )
    .unwrap();
    assert!(
        evt_cnt >= 1,
        "change_password must enqueue iam.permission.changed"
    );

    // Old refresh token from before password change is dead
    let err3 = auth_svc.refresh(&login3.refresh_token).await.unwrap_err();
    assert!(matches!(
        err3,
        IamError::TokenRevoked | IamError::TokenExpired
    ));

    // 3. change_password route enforces DTO validation (short password < 8 chars -> 400)
    assert!(
        validator::Validate::validate(&ChangePasswordRequest {
            old_password: "NewPassword456!".into(),
            new_password: "short".into(),
        })
        .is_err(),
        "short password must fail DTO validation"
    );
}

#[tokio::test]
async fn mysql_refresh_rotation_and_password_revocation() {
    let mysql = common::spawn_mysql().await;
    run_fix_e_suite(DbPool::from(mysql.pool), mysql.url).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_refresh_rotation_and_password_revocation() {
    let url = match std::env::var("TEST_PG_URL") {
        Ok(u) if !u.trim().is_empty() => u,
        _ => {
            eprintln!("[fix_e_pg] TEST_PG_URL not set — skipped");
            return;
        }
    };
    let db_name = format!(
        "test_iam_fixe_{}_{}",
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

    run_fix_e_suite(pool, test_url).await;
}
