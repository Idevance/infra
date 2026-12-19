//! Bootstrap 集成测试（WP-BOOTSTRAP-01 / SIMPLIFY）：业务行为验证——
//! 首次初始化、密码契约、Step 状态持久化、中断后显式恢复、幂等与
//! fail-closed。Bootstrap 按**单实例、单请求、顺序执行**实现：
//! 并发仲裁 / 执行权 / Fencing / Watchdog 相关测试已随机制一并移除。
//!
//! 跑在共享 MySQL fixture 上（`TEST_MYSQL_HOST`+`TEST_MYSQL_PORT`，或
//! 本地 testcontainers 回退）。PG 侧由 `bootstrap_pg_test.rs` 覆盖。
//!
//! env 敏感用例（LMMS_INIT_PASSWORD 404 / 403 / 完成后 404）集中在
//! `http_password_contract` 一个 #[tokio::test] 内顺序执行，避免进程级
//! env 竞争；其余用例一律走 `BootstrapService::with_init_password` 注入。

mod common;

use axum::{body::Body, http::Request};
use idevance_common_cache::MemoryCache;
use idevance_common_db::{db_execute, db_fetch_one, DbPool};
use idevance_common_event::MySqlOutboxRepo;
use iam_service::config::{
    AppConfig, Config, ConsulConfig, DatabaseConfig, JwtConfig, RedisConfig,
};
use iam_service::routes::build_router;
use iam_service::service::bootstrap::BootstrapService;
use iam_service::service::token_forward::TokenForwardClient;
use iam_service::state::AppState;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ADMIN_PASSWORD: &str = "First-Admin-Passw0rd!";

#[allow(dead_code)]
struct Ctx {
    state: AppState,
    app: axum::Router,
    _mysql: Option<common::MysqlContainer>,
}

async fn setup() -> Ctx {
    let mysql_h = common::spawn_mysql().await;
    let pool = mysql_h.pool;
    let url = mysql_h.url;

    let config = Config {
        smtp: Default::default(),
        public: Default::default(),
        app: AppConfig {
            name: "iam-service".into(),
            host: "0.0.0.0".into(),
            port: 8080,
        },
        database: DatabaseConfig {
            url: url.clone(),
            max_connections: 20,
            min_connections: 2,
        },
        redis: RedisConfig {
            url: "redis://x".into(),
            ttl_sec: 86400,
            prefix: "test:".into(),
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
    let cache = MemoryCache::new(10000);
    let outbox_repo = Arc::new(MySqlOutboxRepo::new(pool.clone()));
    let jwks = Arc::new(
        idevance_common_jwt::JWKSCache::from_pem(include_str!(
            "../../token-service/tests/fixtures/test_token_public.pem"
        ))
        .expect("test public key must parse"),
    );
    // service_jwt 指向 token-service stub（由各用例按需启动并回填 URL）。
    let service_jwt = Arc::new(idevance_common_jwt::ServiceJwtCache::new(
        idevance_common_jwt::ServiceJwtConfig {
            token_service_url: "http://localhost:0".into(),
            bootstrap_token: "test-bt".into(),
            caller_service_name: "iam-service".into(),
            caller_tenant: 1,
            refresh_skew: Duration::from_secs(60),
            request_timeout: Duration::from_secs(5),
        },
        reqwest::Client::new(),
        String::new(),
    ));
    let token_forward = Arc::new(TokenForwardClient::new(service_jwt.clone(), String::new()));
    let state = AppState::new(
        DbPool::from(pool.clone()),
        cache,
        config,
        None,
        outbox_repo,
        jwks,
        service_jwt.clone(),
        token_forward,
    );
    let app = build_router(state.clone());
    Ctx {
        state,
        app,
        _mysql: mysql_h.container,
    }
}

fn svc(ctx: &Ctx) -> BootstrapService {
    BootstrapService::with_init_password(ctx.state.clone(), Some("init-pw-123"))
}

#[allow(dead_code)]
fn svc_no_password(ctx: &Ctx) -> BootstrapService {
    BootstrapService::with_init_password(ctx.state.clone(), None)
}

fn admin_req(username: &str) -> iam_service::dto::BootstrapRequest {
    iam_service::dto::BootstrapRequest {
        username: Some(username.into()),
        password: Some(ADMIN_PASSWORD.into()),
        email: Some("admin@example.com".into()),
        nickname: Some("Bootstrap Admin".into()),
    }
}

fn empty_admin_request() -> iam_service::dto::BootstrapRequest {
    iam_service::dto::BootstrapRequest {
        username: None,
        password: None,
        email: None,
        nickname: None,
    }
}

/// stub token-service：service-jwt mint + bootstrap readiness / ensure-grants。
async fn stub_token_service(identity_ready: bool) -> MockServer {
    let server = MockServer::start().await;
    let now = chrono::Utc::now().timestamp();
    let svc_claims = json!({
        "iss": "token-service", "sub": "iam-service", "aud": "token-service",
        "tid": 1, "iat": now, "exp": now + 3600, "roles": ["service"],
    });
    let service_jwt = idevance_common_jwt::sign_token(
        include_str!("../../token-service/tests/fixtures/test_token_private.pem"),
        &svc_claims,
        Duration::from_secs(3600),
    )
    .expect("sign svc-jwt");

    Mock::given(method("POST"))
        .and(path("/tokens/service-jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": service_jwt, "expires_in": 3600,
        })))
        .mount(&server)
        .await;

    let identity_body = if identity_ready {
        json!({
            "identities": [
                {"owner": "iam-service", "exists": true, "status": "active"},
                {"owner": "notification-service", "exists": true, "status": "active"}
            ],
            "grants": [
                {"owner": "iam-service", "audience": "token-service", "exists": true, "status": "active", "system_managed": true},
                {"owner": "notification-service", "audience": "iam-service", "exists": true, "status": "active", "system_managed": true}
            ]
        })
    } else {
        json!({
            "identities": [
                {"owner": "iam-service", "exists": true, "status": "active"},
                {"owner": "notification-service", "exists": false, "status": null}
            ],
            "grants": []
        })
    };
    Mock::given(method("GET"))
        .and(path("/internal/bootstrap/readiness"))
        .respond_with(ResponseTemplate::new(200).set_body_json(identity_body.clone()))
        .mount(&server)
        .await;

    let ensure_body = if identity_ready {
        json!({
            "ensured": [
                {"owner": "iam-service", "audience": "token-service", "exists": true, "status": "active", "system_managed": true},
                {"owner": "notification-service", "audience": "iam-service", "exists": true, "status": "active", "system_managed": true}
            ],
            "conflicts": []
        })
    } else {
        json!({"ensured": [], "conflicts": []})
    };
    Mock::given(method("POST"))
        .and(path("/internal/bootstrap/ensure-grants"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ensure_body))
        .mount(&server)
        .await;

    server
}

/// 把 state 的 token-service 指向 stub。
fn point_state_to(state: &AppState, uri: &str) -> AppState {
    let mut s = state.clone();
    let service_jwt = Arc::new(idevance_common_jwt::ServiceJwtCache::new(
        idevance_common_jwt::ServiceJwtConfig {
            token_service_url: uri.to_string(),
            bootstrap_token: "test-bt".into(),
            caller_service_name: "iam-service".into(),
            caller_tenant: 1,
            refresh_skew: Duration::from_secs(60),
            request_timeout: Duration::from_secs(5),
        },
        reqwest::Client::new(),
        String::new(),
    ));
    let token_forward = Arc::new(TokenForwardClient::new(
        service_jwt.clone(),
        uri.to_string(),
    ));
    s.service_jwt = service_jwt;
    s.token_forward = token_forward;
    s
}

async fn latest_request_id(pool: &DbPool) -> i64 {
    let (id,): (i64,) = db_fetch_one!(
        pool,
        (i64,),
        "SELECT id FROM iam_bootstrap_init_requests ORDER BY id DESC LIMIT 1"
    )
    .unwrap();
    id
}

/// 把指定步骤回拨为 pending + 总状态 failed（模拟中断）。
async fn rewind_steps(pool: &DbPool, rid: i64, keys: &[&str]) {
    let (steps,): (Option<serde_json::Value>,) = db_fetch_one!(
        pool,
        (Option<serde_json::Value>,),
        "SELECT steps FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();
    let mut steps = steps.unwrap();
    for step in steps["steps"].as_array_mut().unwrap() {
        if keys.contains(&step["key"].as_str().unwrap_or("")) {
            step["status"] = json!("pending");
        }
    }
    db_execute!(
        pool,
        "UPDATE iam_bootstrap_init_requests SET steps = ?, status = 'failed', last_error = NULL WHERE id = ?",
        steps,
        rid
    )
    .unwrap();
}

async fn steps_json(pool: &DbPool, rid: i64) -> serde_json::Value {
    let (steps,): (Option<serde_json::Value>,) = db_fetch_one!(
        pool,
        (Option<serde_json::Value>,),
        "SELECT steps FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();
    steps.unwrap()
}

async fn run_full_bootstrap(ctx: &Ctx, stub_uri: &str, username: &str) {
    let state = point_state_to(&ctx.state, stub_uri);
    BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub_uri.to_string())
        .bootstrap(admin_req(username), Some("init-pw-123".into()))
        .await
        .expect("full bootstrap must succeed");
}

// ── 5.1 基础契约（HTTP 层，env 串行段）────────────────────────────────────

#[tokio::test]
async fn http_password_contract() {
    let ctx = setup().await;
    std::env::remove_var("LMMS_INIT_PASSWORD");

    // 未配置密码 → 404（GET/POST 皆然，且不产生初始化记录）。
    for req in [
        Request::builder()
            .uri("/v1/bootstrap/status")
            .body(Body::empty())
            .unwrap(),
        Request::builder()
            .method("POST")
            .uri("/v1/bootstrap")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap(),
    ] {
        let resp = ctx.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status().as_u16(), 404, "disabled bootstrap → 404");
    }
    let (n,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_bootstrap_init_requests"
    )
    .unwrap();
    assert_eq!(
        n, 0,
        "no init request may be created when bootstrap is disabled"
    );

    // 配置密码：无 Header → 403；错误密码 → 403。
    std::env::set_var("LMMS_INIT_PASSWORD", "env-init-pw");
    let service = BootstrapService::new(ctx.state.clone());
    let err = service
        .bootstrap(admin_req("admin"), None)
        .await
        .expect_err("missing header must be rejected");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapPasswordMismatch
    ));
    let err = service
        .bootstrap(admin_req("admin"), Some("wrong".into()))
        .await
        .expect_err("wrong password must be rejected");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapPasswordMismatch
    ));

    // status 同样要求正确密码。
    let err = service
        .status(Some("wrong".into()))
        .await
        .expect_err("status wrong password must be rejected");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapPasswordMismatch
    ));

    std::env::remove_var("LMMS_INIT_PASSWORD");
}

/// 首次 Bootstrap 全流程成功：租户 + 首管理员 + 双角色 + 内部身份与
/// Grant；每步状态持久化；完成后 status/POST 均 404（永久关闭）。
#[tokio::test]
async fn first_bootstrap_success_then_404() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    run_full_bootstrap(&ctx, &stub.uri(), "admin").await;
    let rid = latest_request_id(&ctx.state.db).await;

    // 每步状态持久化：7 步全部 completed。
    let steps = steps_json(&ctx.state.db, rid).await;
    for step in steps["steps"].as_array().unwrap() {
        assert_eq!(
            step["status"], "completed",
            "step {} must be completed",
            step["key"]
        );
    }

    // 业务对象：租户 1 active；恰一个管理员；恰两组角色绑定。
    let (tenant,): (String,) = db_fetch_one!(
        ctx.state.db,
        (String,),
        "SELECT status FROM iam_tenants WHERE id = 1"
    )
    .unwrap();
    assert_eq!(tenant, "active");
    let (users,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = 'admin'"
    )
    .unwrap();
    assert_eq!(users, 1);
    let (bindings,): (i64,) =
        db_fetch_one!(ctx.state.db, (i64,), "SELECT COUNT(*) FROM iam_user_roles").unwrap();
    assert_eq!(bindings, 2, "platform_admin + tenant_admin bound");

    // 认领列持久化（S03/S04 无凭据恢复的根基）。
    let (admin_id,): (Option<String>,) = db_fetch_one!(
        ctx.state.db,
        (Option<String>,),
        "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();
    assert!(admin_id.is_some(), "admin_user_id must be persisted");

    // 完成后 POST/status → 404。
    let err = BootstrapService::with_init_password(
        point_state_to(&ctx.state, &stub.uri()),
        Some("init-pw-123"),
    )
    .bootstrap(admin_req("admin"), Some("init-pw-123".into()))
    .await
    .expect_err("bootstrap must be closed after completion");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapCompleted
    ));
    let status_err = BootstrapService::with_init_password(ctx.state.clone(), Some("init-pw-123"))
        .status(Some("init-pw-123".into()))
        .await
        .expect_err("status must 404 after completion");
    assert!(matches!(
        status_err,
        iam_service::error::IamError::BootstrapCompleted
    ));
}

/// 首管理员已存在但 Bootstrap 中途失败 → 恢复时凭据匹配走幂等恢复；
/// 凭据不匹配 → 冲突不覆盖（不重置已认领身份）。
#[tokio::test]
async fn admin_conflict_not_overwritten() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    run_full_bootstrap(&ctx, &stub.uri(), "admin").await;
    let rid = latest_request_id(&ctx.state.db).await;

    // 回拨 S02/S03 pending + 状态 failed（模拟中途失败）——S02 重跑会
    // 走已认领分支校验凭据（用户名+密码必须匹配已认领身份）。
    rewind_steps(
        &ctx.state.db,
        rid,
        &["first_admin_user", "admin_platform_role"],
    )
    .await;

    // 同名 + 相同密码 → 幂等恢复成功（Check-first：用户已存在且密码
    // 匹配 → 补齐剩余步骤，不重复创建）。
    let state = point_state_to(&ctx.state, &stub.uri());
    let resp = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri())
        .bootstrap(admin_req("admin"), Some("init-pw-123".into()))
        .await
        .expect("recovery with matching credentials must succeed");
    assert_eq!(resp.status, "completed");
    let (users,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = 'admin'"
    )
    .unwrap();
    assert_eq!(users, 1, "admin must not be duplicated");

    // 不同密码 → 冲突（不覆盖已认领身份）。回拨 S02 重走认领校验。
    rewind_steps(
        &ctx.state.db,
        rid,
        &["first_admin_user", "admin_tenant_role"],
    )
    .await;
    let wrong = iam_service::dto::BootstrapRequest {
        username: Some("admin".into()),
        password: Some("Different-Passw0rd!".into()),
        email: None,
        nickname: None,
    };
    let err = BootstrapService::with_init_password(
        point_state_to(&ctx.state, &stub.uri()),
        Some("init-pw-123"),
    )
    .with_token_service_url(stub.uri())
    .bootstrap(wrong, Some("init-pw-123".into()))
    .await
    .expect_err("mismatched credentials must conflict");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapConflict(_)
    ));
}

/// S05 依赖失败：Step 状态正确保留（failed + 已完成步骤不回退）；
/// 依赖恢复后显式触发完成剩余步骤，不重复创建业务对象。
#[tokio::test]
async fn recovery_after_dependency_failure() {
    let ctx = setup().await;
    // 无 stub：S05 连接失败。
    let service = svc(&ctx);

    let err = service
        .bootstrap(admin_req("admin"), Some("init-pw-123".into()))
        .await
        .expect_err("S05 dependency failure expected");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapDependencyUnavailable
    ));

    // 总状态 failed；S01-S04 已完成并持久化；错误摘要落库。
    let (status, last_error): (String, Option<String>) = db_fetch_one!(
        ctx.state.db,
        (String, Option<String>),
        "SELECT status, last_error FROM iam_bootstrap_init_requests WHERE status = 'failed'"
    )
    .unwrap();
    assert_eq!(status, "failed");
    assert_eq!(last_error.as_deref(), Some("dependency_unavailable"));
    let (s04_done,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_user_roles ur JOIN iam_roles r ON r.id = ur.role_id \
         WHERE r.code = 'tenant_admin'"
    )
    .unwrap();
    assert_eq!(
        s04_done, 1,
        "local steps S01-S04 complete before dependency failure"
    );

    // 恢复：token-service 就绪后重试 → 全部完成，且不重复创建。
    let stub = stub_token_service(true).await;
    let state = point_state_to(&ctx.state, &stub.uri());
    let recovery = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri());
    let resp = recovery
        .bootstrap(admin_req("admin"), Some("init-pw-123".into()))
        .await
        .expect("recovery must succeed");
    assert_eq!(resp.status, "completed");

    let (users,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = 'admin'"
    )
    .unwrap();
    assert_eq!(users, 1, "admin must not be duplicated across recovery");
    let (bindings,): (i64,) =
        db_fetch_one!(ctx.state.db, (i64,), "SELECT COUNT(*) FROM iam_user_roles").unwrap();
    assert_eq!(bindings, 2, "role bindings must not be duplicated");
}

/// 跨服务不确定结果：token-service 创建成功但 IAM 持久化步骤状态前
/// 崩溃（模拟：手工把 steps JSON 中的 token 步骤回拨为 pending）→
/// 恢复走 Check 确认而非重复创建；COMMIT 结果不明确的步骤不会被
/// 误标完成——以实际对象状态为准。
#[tokio::test]
async fn recovery_confirms_remote_steps_via_check() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    let state = point_state_to(&ctx.state, &stub.uri());
    let service = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri());

    service
        .bootstrap(admin_req("admin"), Some("init-pw-123".into()))
        .await
        .expect("first bootstrap must succeed");
    let rid = latest_request_id(&ctx.state.db).await;

    // 回拨 token 步骤为 pending（模拟 IAM 崩溃时未持久化步骤状态）。
    rewind_steps(
        &ctx.state.db,
        rid,
        &[
            "internal_identities",
            "grant_iam_to_token",
            "grant_ntf_to_iam",
        ],
    )
    .await;

    // 恢复：Check-first 确认远端已完成 → 幂等标记完成，不重复创建。
    let state = point_state_to(&ctx.state, &stub.uri());
    let resp = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri())
        .bootstrap(empty_admin_request(), Some("init-pw-123".into()))
        .await
        .expect("recovery must confirm remote steps and complete");
    assert_eq!(resp.status, "completed");
}

// ── 无凭据恢复（S03/S04 按持久化 admin_user_id 绑定）────────────────────

/// S02 completed、S03/S04 pending → 无凭据恢复成功（无需重新提交管理员
/// 凭据），绑定到持久化的 admin_user_id，不重复创建。
#[tokio::test]
async fn s03_s04_pending_recovers_without_credentials() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    run_full_bootstrap(&ctx, &stub.uri(), "admin").await;
    let rid = latest_request_id(&ctx.state.db).await;
    let (admin_id,): (Option<String>,) = db_fetch_one!(
        ctx.state.db,
        (Option<String>,),
        "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();
    let admin_id = admin_id.expect("admin claimed");

    // 回拨 S03/S04 pending + 状态 failed（模拟中断；无凭据场景）。
    rewind_steps(
        &ctx.state.db,
        rid,
        &["admin_platform_role", "admin_tenant_role"],
    )
    .await;

    // 无凭据（empty_admin_request）恢复成功。
    let state = point_state_to(&ctx.state, &stub.uri());
    let resp = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri())
        .bootstrap(empty_admin_request(), Some("init-pw-123".into()))
        .await
        .expect("recovery after S02 must not require credentials");
    assert_eq!(resp.status, "completed");
    assert_eq!(resp.admin_username.as_deref(), Some("admin"));

    let (bindings,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_user_roles WHERE user_id = ?",
        &admin_id
    )
    .unwrap();
    assert_eq!(
        bindings, 2,
        "platform_admin + tenant_admin both bound to claimed admin"
    );
}

/// S02 completed 但 admin_user_id 认领缺失（历史异常数据）→ S03/S04
/// fail-closed（冲突，不猜测身份）。
#[tokio::test]
async fn s03_s04_missing_claim_fails_closed() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    run_full_bootstrap(&ctx, &stub.uri(), "admin").await;
    let rid = latest_request_id(&ctx.state.db).await;

    // 清空认领列 + 回拨 S03 pending + 状态 failed。
    db_execute!(
        ctx.state.db,
        "UPDATE iam_bootstrap_init_requests SET admin_user_id = NULL WHERE id = ?",
        rid
    )
    .unwrap();
    rewind_steps(&ctx.state.db, rid, &["admin_platform_role"]).await;

    let state = point_state_to(&ctx.state, &stub.uri());
    let err = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri())
        .bootstrap(empty_admin_request(), Some("init-pw-123".into()))
        .await
        .expect_err("missing claim must fail closed");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapConflict(_)
    ));
}

/// 已认领用户被人工删除 → 恢复 fail-closed（不自动重建替代管理员）。
#[tokio::test]
async fn claimed_user_missing_fails_closed() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    run_full_bootstrap(&ctx, &stub.uri(), "admin").await;
    let rid = latest_request_id(&ctx.state.db).await;
    let (admin_id,): (Option<String>,) = db_fetch_one!(
        ctx.state.db,
        (Option<String>,),
        "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();
    let admin_id = admin_id.expect("admin claimed");

    // 人工删除管理员 + 回拨 S03 pending。
    db_execute!(
        ctx.state.db,
        "UPDATE iam_users SET deleted_at = NOW() WHERE id = ?",
        &admin_id
    )
    .unwrap();
    rewind_steps(&ctx.state.db, rid, &["admin_platform_role"]).await;

    let state = point_state_to(&ctx.state, &stub.uri());
    let err = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri())
        .bootstrap(empty_admin_request(), Some("init-pw-123".into()))
        .await
        .expect_err("deleted admin must fail closed");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapConflict(_)
    ));
}

/// S02 completed 后恢复：不同用户名提交 → 冲突（身份已被认领，不允许
/// 静默替换），且已有绑定/用户不受影响。
#[tokio::test]
async fn different_username_recovery_conflicts() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    run_full_bootstrap(&ctx, &stub.uri(), "admin").await;
    let rid = latest_request_id(&ctx.state.db).await;
    rewind_steps(&ctx.state.db, rid, &["admin_platform_role"]).await;

    // 回拨 S02 重走认领校验（不同用户名必须与已认领身份冲突）。
    rewind_steps(&ctx.state.db, rid, &["first_admin_user"]).await;
    let impostor = iam_service::dto::BootstrapRequest {
        username: Some("impostor".into()),
        password: Some(ADMIN_PASSWORD.into()),
        email: None,
        nickname: None,
    };
    let state = point_state_to(&ctx.state, &stub.uri());
    let err = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri())
        .bootstrap(impostor, Some("init-pw-123".into()))
        .await
        .expect_err("different username must conflict with claimed identity");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapConflict(_)
    ));

    // 身份未被替换。
    let (users,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = 'impostor' AND deleted_at IS NULL"
    )
    .unwrap();
    assert_eq!(users, 0, "impostor must not be created");
}

// ── P2-02：failed 状态持久化错误不得静默忽略 ─────────────────────────────

use iam_service::service::bootstrap::{
    executor, finalize_completion, persist_step_failure, persist_step_state,
};

/// 持久化失败（表不可写）→ Internal 且带 request_id 定位，绝不伪装成
/// 原业务错误；持久化成功 → 原业务错误透传 + DB 落 failed；0 行命中
/// → Internal（不允许 0 行更新时假定状态已持久化）。
#[tokio::test]
async fn failed_state_persist_failure_is_surfaced_as_internal() {
    let mysql_h = common::spawn_mysql().await;
    let p = &mysql_h.pool;
    let pool = idevance_common_db::DbPool::from(mysql_h.pool.clone());

    let rid = executor::create_request(&pool)
        .await
        .expect("create request");

    // 注入：init requests 表改名 → mark_step_failed 的 UPDATE 必失败。
    sqlx::query("RENAME TABLE iam_bootstrap_init_requests TO iam_bootstrap_init_requests_inject")
        .execute(p)
        .await
        .expect("rename table (inject persist failure)");
    let err = persist_step_failure(
        &pool,
        rid,
        "default_tenant",
        &json!({}),
        "step_conflict",
        iam_service::error::IamError::BootstrapStepFailed("step default_tenant failed".into()),
    )
    .await;
    sqlx::query("RENAME TABLE iam_bootstrap_init_requests_inject TO iam_bootstrap_init_requests")
        .execute(p)
        .await
        .expect("restore table name");

    match err {
        iam_service::error::IamError::Internal(msg) => {
            assert!(
                msg.contains("failed-state persist failed"),
                "must surface persist failure, got: {msg}"
            );
            assert!(
                msg.contains(&rid.to_string()),
                "must carry request id: {msg}"
            );
        }
        other => panic!("expected Internal, got {other:?}"),
    }

    // 正常路径：持久化成功 → 原业务错误透传 + 总状态落 failed。
    let err = persist_step_failure(
        &pool,
        rid,
        "default_tenant",
        &json!({"steps": "injected"}),
        "step_conflict",
        iam_service::error::IamError::BootstrapStepFailed("step default_tenant failed".into()),
    )
    .await;
    assert!(
        matches!(err, iam_service::error::IamError::BootstrapStepFailed(_)),
        "business error must pass through when persist succeeds, got {err:?}"
    );
    let (status,): (String,) =
        sqlx::query_as("SELECT status FROM iam_bootstrap_init_requests WHERE id = ?")
            .bind(rid)
            .fetch_one(p)
            .await
            .expect("fetch status");
    assert_eq!(status, "failed");

    // 0 行路径：目标记录不存在 → Internal（不假定持久化成功）。
    let err = persist_step_failure(
        &pool,
        999_999,
        "default_tenant",
        &json!({}),
        "x",
        iam_service::error::IamError::BootstrapStepFailed("step default_tenant failed".into()),
    )
    .await;
    match err {
        iam_service::error::IamError::Internal(msg) => {
            assert!(msg.contains("affected 0 rows"), "msg: {msg}");
        }
        other => panic!("expected Internal for 0-row update, got {other:?}"),
    }
}

/// P2-02：persist_step_progress / mark_completed 更新 0 行绝不视为成功
/// （记录不存在 / 状态前置不满足都回查原因）；正常路径不受影响。
#[tokio::test]
async fn persist_rowcount_anomalies_are_surfaced_as_internal() {
    let mysql_h = common::spawn_mysql().await;
    let p = &mysql_h.pool;
    let pool = idevance_common_db::DbPool::from(mysql_h.pool.clone());

    let rid = executor::create_request(&pool)
        .await
        .expect("create request");

    // 正常路径：running 记录 persist 恰 1 行。
    persist_step_state(&pool, rid, &json!({"steps": "v1"}), chrono::Utc::now())
        .await
        .expect("persist on running record");

    // mark_completed 正常路径：恰 1 行，总状态落 completed。
    finalize_completion(&pool, rid, &json!({"steps": "v1"}), chrono::Utc::now())
        .await
        .expect("finalize on running record");
    let (status,): (String,) =
        sqlx::query_as("SELECT status FROM iam_bootstrap_init_requests WHERE id = ?")
            .bind(rid)
            .fetch_one(p)
            .await
            .expect("fetch status");
    assert_eq!(status, "completed");

    // persist_step_progress 0 行——记录不存在：Internal + 原因回查。
    let err = persist_step_state(&pool, 999_999, &json!({}), chrono::Utc::now())
        .await
        .expect_err("persist on missing record must fail");
    match err {
        iam_service::error::IamError::Internal(msg) => {
            assert!(msg.contains("affected 0 rows"), "msg: {msg}");
            assert!(msg.contains("does not exist"), "must carry cause: {msg}");
        }
        other => panic!("expected Internal, got {other:?}"),
    }

    // persist_step_progress 0 行——状态前置不满足（completed 不在
    // running/failed 白名单）：Internal + 原因回查指向实际状态。
    let err = persist_step_state(&pool, rid, &json!({}), chrono::Utc::now())
        .await
        .expect_err("persist on completed record must fail");
    match err {
        iam_service::error::IamError::Internal(msg) => {
            assert!(msg.contains("affected 0 rows"), "msg: {msg}");
            assert!(
                msg.contains("status = completed"),
                "must carry cause: {msg}"
            );
        }
        other => panic!("expected Internal, got {other:?}"),
    }

    // mark_completed 0 行——记录不存在：Internal。
    let err = finalize_completion(&pool, 999_999, &json!({}), chrono::Utc::now())
        .await
        .expect_err("finalize on missing record must fail");
    match err {
        iam_service::error::IamError::Internal(msg) => {
            assert!(msg.contains("affected 0 rows"), "msg: {msg}");
            assert!(msg.contains("does not exist"), "must carry cause: {msg}");
        }
        other => panic!("expected Internal, got {other:?}"),
    }
}
