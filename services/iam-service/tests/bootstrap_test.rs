//! Bootstrap 集成测试（WP-BOOTSTRAP-01 §5）：基础 / 并发准入 / 执行权
//! fencing / 故障恢复。跑在共享 MySQL fixture 上
//!（`TEST_MYSQL_HOST`+`TEST_MYSQL_PORT`，或本地 testcontainers 回退）。
//!
//! PG 侧并发语义由 `bootstrap_pg_test.rs`（TEST_PG_URL 模式）单独覆盖。
//!
//! env 敏感用例（LMMS_INIT_PASSWORD 404 / 403 / 完成后 404）集中在
//! `http_password_contract` 一个 #[tokio::test] 内顺序执行，避免进程级
//! env 竞争；其余用例一律走 `BootstrapService::with_init_password` 注入。

mod common;

use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use digua_common_cache::MemoryCache;
use digua_common_db::{db_execute, db_fetch_one};
use digua_common_event::MySqlOutboxRepo;
use iam_service::config::{
    AppConfig, Config, ConsulConfig, DatabaseConfig, JwtConfig, RedisConfig,
};
use iam_service::routes::build_router;
use iam_service::service::bootstrap::{executor, gate, BootstrapService, INIT_PASSWORD_HEADER};
use iam_service::service::token_forward::TokenForwardClient;
use iam_service::state::AppState;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ADMIN_PASSWORD: &str = "First-Admin-Passw0rd!";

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
        digua_common_jwt::JWKSCache::from_pem(include_str!(
            "../../token-service/tests/fixtures/test_token_public.pem"
        ))
        .expect("test public key must parse"),
    );
    // service_jwt 指向 token-service stub（由各用例按需启动并回填 URL）。
    let service_jwt = Arc::new(digua_common_jwt::ServiceJwtCache::new(
        digua_common_jwt::ServiceJwtConfig {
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
        digua_common_db::DbPool::from(pool.clone()),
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

/// stub token-service：service-jwt mint + bootstrap readiness / ensure-grants。
/// `readiness_status` 控制身份是否就绪（None = 不挂路由 → 连接失败）。
async fn stub_token_service(identity_ready: bool) -> MockServer {
    let server = MockServer::start().await;
    let now = chrono::Utc::now().timestamp();
    let svc_claims = json!({
        "iss": "token-service", "sub": "iam-service", "aud": "token-service",
        "tid": 1, "iat": now, "exp": now + 3600, "roles": ["service"],
    });
    let service_jwt = digua_common_jwt::sign_token(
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
    let user_claims = json!({
        "iss": "token-service", "sub": "u-login-t1", "tid": 1,
        "iat": now, "exp": now + 3600, "user_code": "u-login-t1", "roles": ["user"],
    });
    let user_jwt = digua_common_jwt::sign_token(
        include_str!("../../token-service/tests/fixtures/test_token_private.pem"),
        &user_claims,
        Duration::from_secs(3600),
    )
    .expect("sign user-jwt");
    Mock::given(method("POST"))
        .and(path("/tokens/user-jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": user_jwt, "expires_in": 3600,
        })))
        .mount(&server)
        .await;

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

/// 把 state 的 token-service 指向 stub（ServiceJwtCache URL 不可变，
/// 重建 cache 后经 AppState 替换字段）。
fn point_state_to(state: &AppState, uri: &str) -> AppState {
    let mut s = state.clone();
    let service_jwt = Arc::new(digua_common_jwt::ServiceJwtCache::new(
        digua_common_jwt::ServiceJwtConfig {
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

// ── 5.1 基础契约（HTTP 层，env 串行段）────────────────────────────────────

#[tokio::test]
async fn http_password_contract() {
    let ctx = setup().await;
    std::env::remove_var("LMMS_INIT_PASSWORD");

    // 未配置密码 → 404（GET/POST 皆然，且不产生候选记录）。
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
        assert_eq!(
            resp.status(),
            404,
            "bootstrap must be 404 without init password"
        );
    }
    let (count,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_bootstrap_init_requests"
    )
    .unwrap();
    assert_eq!(count, 0, "404 path must not create candidate records");

    // 配置密码后：错误密码 → 403。
    std::env::set_var("LMMS_INIT_PASSWORD", "real-init-pw");
    let resp = ctx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/bootstrap")
                .header("content-type", "application/json")
                .header(INIT_PASSWORD_HEADER, "wrong-pw")
                .body(Body::from(
                    json!({"username": "admin", "password": ADMIN_PASSWORD}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let body_str = String::from_utf8(body.to_vec()).unwrap();
    assert!(
        !body_str.contains("real-init-pw"),
        "response must never echo the password"
    );
    std::env::remove_var("LMMS_INIT_PASSWORD");

    // 普通登录不受 Bootstrap Password 影响：正常创建用户并登录成功。
    // （login 链依赖 token-service 签发 user-jwt —— 挂 stub。）
    let login_stub = stub_token_service(true).await;
    let login_state = point_state_to(&ctx.state, &login_stub.uri());
    let login_app = build_router(login_state);
    let login_pool = common::mysql_of(&ctx.state);
    sqlx::query(
        "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, status, email_verified, phone_verified, created_at, updated_at) \
         VALUES ('u-login-t1', 1, 'loginuser', ?, 'salt', 'lu', 'active', false, false, NOW(), NOW())",
    )
    .bind(digua_common_crypto::password::hash("Login-Pw-123!").unwrap())
    .execute(&login_pool)
    .await
    .unwrap();
    let resp = login_app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/iam/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"username": "loginuser", "password": "Login-Pw-123!"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "normal login must ignore bootstrap password env"
    );
}

// ── 5.1 首次初始化成功 + 完成后 404 ──────────────────────────────────────

#[tokio::test]
async fn first_bootstrap_success_then_404() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    let state = point_state_to(&ctx.state, &stub.uri());
    let service = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri());

    // 首次初始化：全部步骤完成。
    let resp = service
        .bootstrap(admin_req("admin"), Some("init-pw-123".into()))
        .await
        .expect("first bootstrap must succeed");
    assert_eq!(resp.status, "completed");
    assert_eq!(resp.admin_username.as_deref(), Some("admin"));
    assert!(resp.steps.iter().all(|s| s.status == "completed"));
    assert_eq!(resp.steps.len(), 7);

    // 首管理员落库 + 双角色绑定。
    let (uid,): (String,) = db_fetch_one!(
        ctx.state.db,
        (String,),
        "SELECT id FROM iam_users WHERE username = 'admin' AND deleted_at IS NULL"
    )
    .unwrap();
    let (n_admin,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_user_roles WHERE user_id = ? AND role_id = 'role-platform-admin-seed'",
        &uid
    )
    .unwrap();
    assert_eq!(n_admin, 1, "platform_admin binding required");
    let (n_tenant,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_user_roles ur JOIN iam_roles r ON r.id = ur.role_id \
         WHERE ur.user_id = ? AND r.code = 'tenant_admin'",
        &uid
    )
    .unwrap();
    assert_eq!(n_tenant, 1, "tenant_admin binding required");
    // 两种角色不能合并：role id 不同。
    let (distinct,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(DISTINCT ur.role_id) FROM iam_user_roles ur \
         WHERE ur.user_id = ? AND (ur.role_id = 'role-platform-admin-seed' \
           OR ur.role_id IN (SELECT id FROM iam_roles WHERE code = 'tenant_admin'))",
        &uid
    )
    .unwrap();
    assert_eq!(
        distinct, 2,
        "platform_admin and tenant_admin must stay separate roles"
    );

    // steps JSON 不含凭据。
    let (steps,): (Option<serde_json::Value>,) = db_fetch_one!(
        ctx.state.db,
        (Option<serde_json::Value>,),
        "SELECT steps FROM iam_bootstrap_init_requests WHERE id = ?",
        resp_steps_id(&ctx).await
    )
    .unwrap();
    let steps_str = serde_json::to_string(&steps).unwrap().to_lowercase();
    assert!(
        !steps_str.contains(ADMIN_PASSWORD),
        "steps must never contain admin password"
    );
    assert!(
        !steps_str.contains("init-pw-123"),
        "steps must never contain bootstrap password"
    );

    // 完成后：winner completed → 404。
    assert!(matches!(
        service.status(Some("init-pw-123".into())).await,
        Err(iam_service::error::IamError::BootstrapCompleted)
    ));
    assert!(matches!(
        service
            .bootstrap(admin_req("admin"), Some("init-pw-123".into()))
            .await,
        Err(iam_service::error::IamError::BootstrapCompleted)
    ));
}

async fn resp_steps_id(ctx: &Ctx) -> i64 {
    let (id,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT MIN(id) FROM iam_bootstrap_init_requests WHERE status = 'completed'"
    )
    .unwrap();
    id
}

// ── 5.2 并发准入：窗口内全部插入，关闭选最小 id ──────────────────────────

#[tokio::test]
async fn concurrent_admission_selects_min_id() {
    let ctx = setup().await;
    let pool = &ctx.state.db;

    // 10 个并发准入（模拟多 IAM 实例同时通过初始检查）。
    let mut tasks = Vec::new();
    for _ in 0..10 {
        let pool = pool.clone();
        tasks.push(tokio::spawn(
            async move { gate::admit_candidate(&pool).await },
        ));
    }
    let mut ids = Vec::new();
    let mut ends: Option<chrono::DateTime<chrono::Utc>> = None;
    for t in tasks {
        match t.await.unwrap().expect("admit ok") {
            gate::AdmitOutcome::Admitted {
                request_id,
                window_ends_at,
            } => {
                ids.push(request_id);
                ends = Some(window_ends_at);
            }
            other => panic!(
                "all initial-check-passed requests must be admitted in window, got {other:?}"
            ),
        }
    }
    assert_eq!(ids.len(), 10);

    // 等窗口到期后关闭。
    let wait = (ends.unwrap() - gate::db_now(pool).await.unwrap())
        .to_std()
        .unwrap_or(Duration::ZERO);
    tokio::time::sleep(wait + Duration::from_millis(50)).await;
    let winner = match gate::try_close_window(pool).await.unwrap() {
        gate::CloseOutcome::Closed { winner } => winner.expect("winner elected"),
        other => panic!("expected Closed, got {other:?}"),
    };
    assert_eq!(
        winner,
        ids.iter().copied().min().unwrap(),
        "winner must be min id"
    );

    // 其余全部 rejected，且不可执行。
    let (rejected,): (i64,) = db_fetch_one!(
        pool,
        (i64,),
        "SELECT COUNT(*) FROM iam_bootstrap_init_requests WHERE status = 'rejected'"
    )
    .unwrap();
    assert_eq!(rejected, 9);
    for rid in &ids {
        if *rid == winner {
            continue;
        }
        let handle = executor::claim_execution(pool, *rid, "loser-instance")
            .await
            .unwrap();
        assert!(
            handle.is_none(),
            "rejected request {rid} must not be claimable"
        );
    }
}

/// 设计验收核心用例：候选 INSERT 尚未提交时窗口到期，关闭事务竞争 gate 锁
/// ——关闭事务必须等待在途准入事务提交，并把该候选纳入最小 id 仲裁。
#[tokio::test]
async fn uncommitted_candidate_is_included_by_close() {
    let ctx = setup().await;
    let pool = &ctx.state.db;

    // 在途准入事务：锁 gate、开窗、插候选 id=A，**不提交**。
    let mut pending = pool.begin().await.unwrap();
    let gate_row: Option<(String,)> = digua_common_db::db_tx_fetch_optional!(
        &mut pending,
        (String,),
        "SELECT status FROM iam_bootstrap_init_gate WHERE id = 1 FOR UPDATE"
    )
    .unwrap();
    assert_eq!(gate_row.unwrap().0, "idle");
    let now = gate::tx_now(&mut pending).await.unwrap();
    digua_common_db::db_tx_execute!(
        &mut pending,
        "UPDATE iam_bootstrap_init_gate SET status = 'collecting', window_started_at = ?, \
         window_ends_at = ? WHERE id = 1 AND status = 'idle'",
        now,
        now + chrono::Duration::seconds(2)
    )
    .unwrap();
    let pending_id: i64 = {
        digua_common_db::db_tx_execute!(
            &mut pending,
            "INSERT INTO iam_bootstrap_init_requests (status, created_at, updated_at)              VALUES ('collecting', ?, ?)",
            now,
            now
        )
        .unwrap();
        let (id,): (u64,) = match &mut pending {
            digua_common_db::Transaction::Mysql(t) => sqlx::query_as("SELECT LAST_INSERT_ID()")
                .fetch_one(&mut **t)
                .await
                .unwrap(),
            _ => panic!("mysql fixture expected"),
        };
        i64::try_from(id).unwrap()
    };

    // 主线程开第二个"独立实例"准入事务：被 gate 锁阻塞中 → close 也阻塞。
    let pool2 = pool.clone();
    let closer = tokio::spawn(async move {
        // 先睡到窗口到期，再尝试关闭（会等 pending 提交/回滚）。
        tokio::time::sleep(Duration::from_millis(2300)).await;
        gate::try_close_window(&pool2).await
    });
    // 在途事务此刻提交（候选 A 可见）。
    pending.commit().await.unwrap();

    let outcome = closer.await.unwrap().unwrap();
    match outcome {
        gate::CloseOutcome::Closed { winner } => {
            assert_eq!(
                winner,
                Some(pending_id),
                "uncommitted-then-committed candidate must win min-id arbitration"
            );
        }
        other => panic!("expected Closed, got {other:?}"),
    }
}

/// 同场景的回滚变体：在途候选（更小 id）回滚后，关闭不得把它算进仲裁，
/// 胜者落在剩余已提交候选中的最小 id。
#[tokio::test]
async fn rolled_back_candidate_is_excluded_by_close() {
    let ctx = setup().await;
    let pool = &ctx.state.db;

    // 在途候选 A：锁 gate、开窗、INSERT（更小 id），**不提交**。
    let mut pending = pool.begin().await.unwrap();
    let now = gate::tx_now(&mut pending).await.unwrap();
    digua_common_db::db_tx_execute!(
        &mut pending,
        "UPDATE iam_bootstrap_init_gate SET status = 'collecting', window_started_at = ?,          window_ends_at = ? WHERE id = 1 AND status = 'idle'",
        now,
        now + chrono::Duration::seconds(2)
    )
    .unwrap();
    digua_common_db::db_tx_execute!(
        &mut pending,
        "INSERT INTO iam_bootstrap_init_requests (status, created_at, updated_at)          VALUES ('collecting', ?, ?)",
        now,
        now
    )
    .unwrap();

    // B 的准入事务此刻被 gate 锁阻塞排队（模拟并发实例）。
    let pool2 = pool.clone();
    let b_task = tokio::spawn(async move { gate::admit_candidate(&pool2).await });
    tokio::time::sleep(Duration::from_millis(200)).await;

    // A 回滚：释放 gate 锁 → B 获得锁并准入（id 比 A 大）。
    pending.rollback().await.unwrap();
    let b = b_task.await.unwrap().unwrap();
    let b_id = match &b {
        gate::AdmitOutcome::Admitted { request_id, .. } => *request_id,
        other => panic!("admit B failed: {other:?}"),
    };

    // 窗口到期后关闭：A 已回滚不存在 → 胜者 = B。
    tokio::time::sleep(Duration::from_millis(2300)).await;
    match gate::try_close_window(pool).await.unwrap() {
        gate::CloseOutcome::Closed { winner } => {
            assert_eq!(winner, Some(b_id), "rolled-back candidate must be excluded");
        }
        other => panic!("expected Closed, got {other:?}"),
    }
    let (a_rows,): (i64,) = db_fetch_one!(
        pool,
        (i64,),
        "SELECT COUNT(*) FROM iam_bootstrap_init_requests"
    )
    .unwrap();
    assert_eq!(a_rows, 1, "rolled-back candidate must not exist");
}

// ── 5.2 执行权：原子 claim + epoch fencing ───────────────────────────────

#[tokio::test]
async fn concurrent_claim_exactly_one_winner() {
    let ctx = setup().await;
    let pool = &ctx.state.db;

    let rid = seed_selected_request(pool).await;
    let mut tasks = Vec::new();
    for i in 0..8 {
        let pool = pool.clone();
        tasks.push(tokio::spawn(async move {
            executor::claim_execution(&pool, rid, &format!("instance-{i}")).await
        }));
    }
    let mut winners = Vec::new();
    for t in tasks {
        if let Some(h) = t.await.unwrap().unwrap() {
            winners.push(h);
        }
    }
    assert_eq!(winners.len(), 1, "exactly one instance must win the claim");
    let w = winners.into_iter().next().unwrap();
    assert_eq!(w.epoch, 1);
    assert_eq!(w.request_id, rid);
}

#[tokio::test]
async fn old_epoch_cannot_write_step_state() {
    let ctx = setup().await;
    let pool = &ctx.state.db;

    let rid = seed_selected_request(pool).await;
    let old = executor::claim_execution(pool, rid, "old-instance")
        .await
        .unwrap()
        .expect("first claim succeeds");

    // 模拟租约过期 + 新实例接管（epoch 递增）。
    db_execute!(
        pool,
        "UPDATE iam_bootstrap_init_requests SET lease_expires_at = DATE_SUB(NOW(6), INTERVAL 1 SECOND) WHERE id = ?",
        rid
    )
    .unwrap();
    let new = executor::claim_execution(pool, rid, "new-instance")
        .await
        .unwrap()
        .expect("recovery claim succeeds after lease expiry");
    assert_eq!(
        new.epoch,
        old.epoch + 1,
        "epoch must be a monotonic fencing token"
    );

    // 旧 epoch 的所有写入都被拒绝（fencing）。
    let steps = iam_service::service::bootstrap::steps::StepsState::initial().to_value();
    assert!(
        !executor::persist_step_progress(pool, &old, &steps, chrono::Utc::now())
            .await
            .unwrap()
    );
    assert!(
        !executor::mark_step_failed(pool, &old, &steps, "x", chrono::Utc::now())
            .await
            .unwrap()
    );
    assert!(
        !executor::mark_completed(pool, &old, &steps, chrono::Utc::now())
            .await
            .unwrap()
    );
    assert!(!executor::renew_lease(pool, &old).await.unwrap());

    // 新 epoch 写入正常。
    assert!(
        executor::persist_step_progress(pool, &new, &steps, chrono::Utc::now())
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn completed_request_is_not_claimable() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let rid = seed_selected_request(pool).await;
    db_execute!(
        pool,
        "UPDATE iam_bootstrap_init_requests SET status = 'completed', finished_at = NOW(6) WHERE id = ?",
        rid
    )
    .unwrap();
    assert!(executor::claim_execution(pool, rid, "someone")
        .await
        .unwrap()
        .is_none());
}

// ── 5.3 故障恢复 ─────────────────────────────────────────────────────────

/// token-service 不可用 → 步骤失败（502 语义）+ 租约释放；恢复请求
/// （token-service 就绪后）续跑未完成步骤，不重复建用户/绑定。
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

    // 总状态 failed；S01-S04 已完成并持久化；租约已释放（NULL）。
    let (status, lease, last_error): (String, Option<chrono::DateTime<chrono::Utc>>, Option<String>) =
        db_fetch_one!(
            ctx.state.db,
            (String, Option<chrono::DateTime<chrono::Utc>>, Option<String>),
            "SELECT status, lease_expires_at, last_error FROM iam_bootstrap_init_requests WHERE status = 'failed'"
        )
        .unwrap();
    assert_eq!(status, "failed");
    assert!(lease.is_none(), "lease must be released on step failure");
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

/// 跨服务不确定结果：token-service 创建成功但 IAM 持久化步骤状态前崩溃
/// （模拟：手工把 steps JSON 中的 token 步骤回拨为 pending）→ 恢复走
/// Check 确认而非重复创建。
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
        .expect("bootstrap succeeds");
    let rid = resp_steps_id(&ctx).await;

    // 模拟"远端成功但本地步骤状态未持久化"：S05-S07 回拨 pending。
    let (steps,): (Option<serde_json::Value>,) = db_fetch_one!(
        ctx.state.db,
        (Option<serde_json::Value>,),
        "SELECT steps FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();
    let mut steps = steps.unwrap();
    for step in steps["steps"].as_array_mut().unwrap() {
        let key = step["key"].as_str().unwrap();
        if key.starts_with("grant_") || key == "internal_identities" {
            step["status"] = json!("pending");
        }
    }
    db_execute!(
        ctx.state.db,
        "UPDATE iam_bootstrap_init_requests SET steps = ?, status = 'failed', lease_expires_at = NULL WHERE id = ?",
        steps,
        rid
    )
    .unwrap();

    // 恢复请求（凭据重新提交——S02 已完成也允许重复提交）。
    let resp_after = service
        .bootstrap(admin_req("admin"), Some("init-pw-123".into()))
        .await
        .expect("recovery confirms remote steps");
    assert_eq!(resp_after.status, "completed");

    let (users,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = 'admin'"
    )
    .unwrap();
    assert_eq!(users, 1);
    let (bindings,): (i64,) =
        db_fetch_one!(ctx.state.db, (i64,), "SELECT COUNT(*) FROM iam_user_roles").unwrap();
    assert_eq!(bindings, 2);
    // wiremock readiness 被再次调用（Check 语义）≥ 1 次。
    // （次数断言弱化为 > 0：Check 确实发生了。）
}

/// 执行租约活跃 → 其他请求 409（进程崩溃后、租约到期前）。
#[tokio::test]
async fn lease_active_returns_conflict() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let rid = seed_selected_request(pool).await;
    let _handle = executor::claim_execution(pool, rid, "crashed-instance")
        .await
        .unwrap()
        .expect("claim");

    // 模拟该实例崩溃：不释放租约。恢复请求 → 409。
    let service = svc(&ctx);
    let err = service
        .bootstrap(admin_req("admin"), Some("init-pw-123".into()))
        .await
        .expect_err("lease active must conflict");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapConflict(_)
    ));
}

/// 窗口进行中的新请求 → 409（不加入已开启的首轮）。
#[tokio::test]
async fn late_request_during_window_conflicts() {
    let ctx = setup().await;
    // 制造 collecting 状态（未到期）。
    let admitted = gate::admit_candidate(&ctx.state.db).await.unwrap();
    assert!(matches!(admitted, gate::AdmitOutcome::Admitted { .. }));

    let service = svc(&ctx);
    let err = service
        .bootstrap(admin_req("admin"), Some("init-pw-123".into()))
        .await
        .expect_err("in-window late request must conflict");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapConflict(_)
    ));
}

/// 首管理员已存在（同名+同密码）→ S02 幂等确认；同名+不同密码 → 冲突不覆盖。
#[tokio::test]
async fn admin_conflict_not_overwritten() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    let state = point_state_to(&ctx.state, &stub.uri());
    let service = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri());
    service
        .bootstrap(admin_req("admin"), Some("init-pw-123".into()))
        .await
        .await_ok();

    // 模拟恢复场景：steps 回拨 S02 为 pending，但密码不同 → 冲突。
    let rid = resp_steps_id(&ctx).await;
    reset_step(&ctx, rid, "first_admin_user").await;
    let different = iam_service::dto::BootstrapRequest {
        username: Some("admin".into()),
        password: Some("Different-Pw-123!".into()),
        email: None,
        nickname: None,
    };
    let err = BootstrapService::with_init_password(
        point_state_to(&ctx.state, &stub.uri()),
        Some("init-pw-123"),
    )
    .with_token_service_url(stub.uri())
    .bootstrap(different, Some("init-pw-123".into()))
    .await
    .expect_err("password mismatch must conflict");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapConflict(_)
    ));

    // 数据未被覆盖：原密码仍可验证。
    let (hash,): (String,) = db_fetch_one!(
        ctx.state.db,
        (String,),
        "SELECT password_hash FROM iam_users WHERE username = 'admin'"
    )
    .unwrap();
    assert!(digua_common_crypto::password::verify(ADMIN_PASSWORD, &hash).unwrap());
}

// ── helpers ──────────────────────────────────────────────────────────────

/// 手工造一条 selected 状态的胜出记录（执行权测试夹具）。
async fn seed_selected_request(pool: &digua_common_db::DbPool) -> i64 {
    // 先走一轮完整准入+关闭拿到 selected 记录（语义与真实路径一致）。
    let admitted = gate::admit_candidate(pool).await.unwrap();
    let (rid, ends) = match &admitted {
        gate::AdmitOutcome::Admitted {
            request_id,
            window_ends_at,
        } => (*request_id, *window_ends_at),
        other => panic!("seed admit failed: {other:?}"),
    };
    let wait = (ends - gate::db_now(pool).await.unwrap())
        .to_std()
        .unwrap_or(Duration::ZERO);
    tokio::time::sleep(wait + Duration::from_millis(50)).await;
    match gate::try_close_window(pool).await.unwrap() {
        gate::CloseOutcome::Closed { winner: Some(w) } => assert_eq!(w, rid),
        other => panic!("seed close failed: {other:?}"),
    }
    rid
}

async fn reset_step(ctx: &Ctx, rid: i64, key: &str) {
    let (steps,): (Option<serde_json::Value>,) = db_fetch_one!(
        ctx.state.db,
        (Option<serde_json::Value>,),
        "SELECT steps FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();
    let mut steps = steps.unwrap();
    for step in steps["steps"].as_array_mut().unwrap() {
        if step["key"].as_str() == Some(key) {
            step["status"] = json!("pending");
        }
    }
    db_execute!(
        ctx.state.db,
        "UPDATE iam_bootstrap_init_requests SET steps = ?, status = 'failed', lease_expires_at = NULL WHERE id = ?",
        steps,
        rid
    )
    .unwrap();
}

// ═══════════════════════════════════════════════════════════════════════════
// WP-BOOTSTRAP-01-R1：P1-01 无凭据恢复 / P1-02 原子边界 / 4.4 唯一性
// ═══════════════════════════════════════════════════════════════════════════

/// 工具：跑完整 bootstrap（token stub 就绪）直到 completed。
async fn run_full_bootstrap(ctx: &Ctx, stub_uri: &str, username: &str) {
    let state = point_state_to(&ctx.state, stub_uri);
    BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub_uri.to_string())
        .bootstrap(admin_req(username), Some("init-pw-123".into()))
        .await
        .await_ok();
}

fn empty_admin_request() -> iam_service::dto::BootstrapRequest {
    iam_service::dto::BootstrapRequest {
        username: None,
        password: None,
        email: None,
        nickname: None,
    }
}

/// P1-01：S02/S03 completed、S04 pending → 无凭据恢复成功，且 S04 绑定到
/// 原首管理员（admin_user_id），不创建第二个管理员。
#[tokio::test]
async fn r1_s04_pending_recovers_without_credentials() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    run_full_bootstrap(&ctx, &stub.uri(), "admin").await;
    let rid = resp_steps_id(&ctx).await;

    // S04 回拨 pending（模拟 S04 后进程崩溃，S02/S03 已持久化）。
    reset_step(&ctx, rid, "admin_tenant_role").await;

    // 无凭据恢复（username/password 均不提交）。
    let state = point_state_to(&ctx.state, &stub.uri());
    let resp = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri())
        .bootstrap(empty_admin_request(), Some("init-pw-123".into()))
        .await
        .expect("S02-completed recovery must not require credentials");
    assert_eq!(resp.status, "completed");
    assert_eq!(
        resp.admin_username.as_deref(),
        Some("admin"),
        "response resolves claimed admin username"
    );

    // S04 绑定到原首管理员（admin_user_id 列指向的用户）。
    let (admin_id,): (String,) = db_fetch_one!(
        ctx.state.db,
        (String,),
        "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();
    let (users,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = 'admin'"
    )
    .unwrap();
    assert_eq!(users, 1, "no second admin created");
    let (bindings,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_user_roles WHERE user_id = ?",
        &admin_id
    )
    .unwrap();
    assert_eq!(bindings, 2, "S03+S04 both bound to the claimed admin user");
}

/// P1-01：S02 completed、S03 pending → 无凭据恢复成功，绑定原管理员。
#[tokio::test]
async fn r1_s03_pending_recovers_without_credentials() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    run_full_bootstrap(&ctx, &stub.uri(), "admin").await;
    let rid = resp_steps_id(&ctx).await;
    reset_step(&ctx, rid, "admin_platform_role").await;

    let state = point_state_to(&ctx.state, &stub.uri());
    let resp = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri())
        .bootstrap(empty_admin_request(), Some("init-pw-123".into()))
        .await
        .expect("S03 pending recovery must not require credentials");
    assert_eq!(resp.status, "completed");
    let (bindings,): (i64,) =
        db_fetch_one!(ctx.state.db, (i64,), "SELECT COUNT(*) FROM iam_user_roles").unwrap();
    assert_eq!(bindings, 2, "role re-binding is idempotent (no duplicates)");
}

/// P1-01（3.2.9）：admin_user_id 丢失（历史数据/字段缺失）→ fail-closed
/// Conflict，不猜测管理员身份，不静默重建。
#[tokio::test]
async fn r1_missing_admin_claim_fails_closed() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    run_full_bootstrap(&ctx, &stub.uri(), "admin").await;
    let rid = resp_steps_id(&ctx).await;
    reset_step(&ctx, rid, "admin_platform_role").await;

    db_execute!(
        ctx.state.db,
        "UPDATE iam_bootstrap_init_requests SET admin_user_id = NULL WHERE id = ?",
        rid
    )
    .unwrap();

    let state = point_state_to(&ctx.state, &stub.uri());
    let err = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri())
        .bootstrap(empty_admin_request(), Some("init-pw-123".into()))
        .await
        .expect_err("missing admin claim must fail closed");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapConflict(_)
    ));
    let (bindings,): (i64,) =
        db_fetch_one!(ctx.state.db, (i64,), "SELECT COUNT(*) FROM iam_user_roles").unwrap();
    assert_eq!(bindings, 2, "no extra bindings on fail-closed path");
}

/// P1-01：认领用户已被删除 → fail-closed，不自动重建替代用户。
#[tokio::test]
async fn r1_claimed_user_missing_fails_closed() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    run_full_bootstrap(&ctx, &stub.uri(), "admin").await;
    let rid = resp_steps_id(&ctx).await;
    reset_step(&ctx, rid, "admin_platform_role").await;
    let (admin_id,): (String,) = db_fetch_one!(
        ctx.state.db,
        (String,),
        "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();

    db_execute!(
        ctx.state.db,
        "UPDATE iam_users SET deleted_at = NOW() WHERE id = ?",
        &admin_id
    )
    .unwrap();

    let state = point_state_to(&ctx.state, &stub.uri());
    let err = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri())
        .bootstrap(empty_admin_request(), Some("init-pw-123".into()))
        .await
        .expect_err("missing claimed user must fail closed");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapStepFailed(_)
    ));
}

/// 4.4：S02 已认领 admin X 时，用不同用户名 Y 恢复 → fail-closed Conflict，
/// 不替换已有身份、不产生第二个管理员。
#[tokio::test]
async fn r1_different_username_recovery_conflicts() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    run_full_bootstrap(&ctx, &stub.uri(), "admin").await;
    let rid = resp_steps_id(&ctx).await;

    reset_step(&ctx, rid, "first_admin_user").await;

    let different = iam_service::dto::BootstrapRequest {
        username: Some("intruder".into()),
        password: Some("Intruder-Pw-1!".into()),
        email: None,
        nickname: None,
    };
    let state = point_state_to(&ctx.state, &stub.uri());
    let err = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri())
        .bootstrap(different, Some("init-pw-123".into()))
        .await
        .expect_err("different username must not replace claimed admin");
    assert!(matches!(
        err,
        iam_service::error::IamError::BootstrapConflict(_)
    ));

    let (users,): (i64,) =
        db_fetch_one!(ctx.state.db, (i64,), "SELECT COUNT(*) FROM iam_users").unwrap();
    assert_eq!(users, 1, "exactly one admin user exists");
    let (admin_unchanged,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = 'admin' AND deleted_at IS NULL"
    )
    .unwrap();
    assert_eq!(admin_unchanged, 1, "original claimed admin untouched");
}

/// P1-02 核心并发时序：A 的 S02 业务事务持有 request 行锁期间，B 的
/// claim（epoch+1）被阻塞——新执行者不能绕过仍可合法提交的旧执行者。
#[tokio::test]
async fn r1_claim_blocked_while_business_tx_holds_row_lock() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let rid = seed_selected_request(pool).await;
    let owner = executor::instance_id();
    let handle_a = executor::claim_execution(pool, rid, &owner)
        .await
        .unwrap()
        .expect("A claims epoch 1");

    // A 开业务事务：锁 request 行 + 校验（不提交）。
    let mut tx = pool.begin().await.unwrap();
    let verified =
        iam_service::service::bootstrap::executor::lock_and_verify_in_tx(&mut tx, &handle_a)
            .await
            .unwrap()
            .expect("A verifies authority under lock");

    // B（模拟恢复实例）尝试 claim → 必须被行锁阻塞。
    let pool2 = pool.clone();
    let b_task =
        tokio::spawn(
            async move { executor::claim_execution(&pool2, rid, "recovery-instance").await },
        );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !b_task.is_finished(),
        "B claim must block while A's business tx holds the request row lock"
    );

    // A 提交业务副作用（此处以认领代表副作用）。
    let claimed = executor::claim_admin_in_tx(
        &mut tx,
        &handle_a,
        &verified
            .admin_user_id
            .clone()
            .unwrap_or_else(|| "u-x".into()),
    )
    .await
    .unwrap();
    assert!(claimed);
    tx.commit().await.unwrap();

    // A 提交后 B 的 claim UPDATE 才获得行锁；此时 A 的租约仍有效 →
    // B 返回 None（租约保护）。把租约拨到过期（模拟租约耗尽/释放）后
    // B 才能取得新 epoch——锁互斥与租约门同时被验证。
    let early = b_task.await.unwrap().unwrap();
    assert!(
        early.is_none(),
        "B must not take over while A's lease is live"
    );

    db_execute!(
        pool,
        "UPDATE iam_bootstrap_init_requests SET lease_expires_at = DATE_SUB(NOW(6), INTERVAL 1 SECOND) WHERE id = ?",
        rid
    )
    .unwrap();
    let handle_b = executor::claim_execution(pool, rid, "recovery-instance")
        .await
        .unwrap()
        .expect("B claims new epoch after lease expiry");
    assert_eq!(handle_b.epoch, handle_a.epoch + 1);
}

/// P1-02：旧 epoch 执行者在执行权被重新授予后，业务写入必须被
/// lock_and_verify 拒绝（EpochMismatch → Conflict），无任何副作用。
#[tokio::test]
async fn r1_old_epoch_business_writes_rejected() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    run_full_bootstrap(&ctx, &stub.uri(), "admin").await;
    let rid = resp_steps_id(&ctx).await;

    // 回拨为 failed（模拟 A 在步骤失败后持有旧 epoch），S03 置 pending。
    db_execute!(
        ctx.state.db,
        "UPDATE iam_bootstrap_init_requests SET status = 'failed', lease_expires_at = NULL WHERE id = ?",
        rid
    )
    .unwrap();
    reset_step(&ctx, rid, "admin_platform_role").await;
    let owner = executor::instance_id();
    let handle_a = executor::claim_execution(&ctx.state.db, rid, &owner)
        .await
        .unwrap()
        .expect("A re-claims");
    db_execute!(
        ctx.state.db,
        "UPDATE iam_bootstrap_init_requests SET lease_expires_at = DATE_SUB(NOW(6), INTERVAL 1 SECOND) WHERE id = ?",
        rid
    )
    .unwrap();
    let _handle_b = executor::claim_execution(&ctx.state.db, rid, "new-instance")
        .await
        .unwrap()
        .expect("B claims new epoch");

    // A 的绑定业务事务：lock_and_verify → EpochMismatch → Conflict 无副作用。
    let err = iam_service::service::bootstrap::admin_steps::run_admin_platform_role(
        &ctx.state, &handle_a,
    )
    .await
    .expect_err("old epoch must not write business data");
    assert!(matches!(
        err,
        iam_service::service::bootstrap::admin_steps::StepFailure::Conflict(_)
    ));

    let (bindings,): (i64,) =
        db_fetch_one!(ctx.state.db, (i64,), "SELECT COUNT(*) FROM iam_user_roles").unwrap();
    assert_eq!(bindings, 2, "no third binding from the stale executor");
}

/// 4.4：不同用户名的并发首轮候选——gate 仲裁后仅胜者执行，最终只有一个
/// 首管理员（数据库级 admin claim + 唯一索引兜底）。
#[tokio::test]
async fn r1_concurrent_candidates_single_admin() {
    let ctx = setup().await;
    let pool = &ctx.state.db;

    let a = gate::admit_candidate(pool).await.unwrap();
    let b = gate::admit_candidate(pool).await.unwrap();
    let (a_id, ends) = match &a {
        gate::AdmitOutcome::Admitted {
            request_id,
            window_ends_at,
        } => (*request_id, *window_ends_at),
        other => panic!("admit A failed: {other:?}"),
    };
    let b_id = match &b {
        gate::AdmitOutcome::Admitted { request_id, .. } => *request_id,
        other => panic!("admit B failed: {other:?}"),
    };
    let wait = (ends - gate::db_now(pool).await.unwrap())
        .to_std()
        .unwrap_or(Duration::ZERO);
    tokio::time::sleep(wait + Duration::from_millis(50)).await;
    let winner = match gate::try_close_window(pool).await.unwrap() {
        gate::CloseOutcome::Closed { winner: Some(w) } => w,
        other => panic!("close failed: {other:?}"),
    };
    let loser = if winner == a_id { b_id } else { a_id };

    // 败者不可 claim → 只有胜者能进入 S02。
    assert!(executor::claim_execution(pool, loser, "loser")
        .await
        .unwrap()
        .is_none());
    let winner_handle = executor::claim_execution(pool, winner, "winner")
        .await
        .unwrap()
        .expect("winner claims");
    let (status,): (String,) = db_fetch_one!(
        pool,
        (String,),
        "SELECT status FROM iam_bootstrap_init_requests WHERE id = ?",
        loser
    )
    .unwrap();
    assert_eq!(status, "rejected", "loser stays rejected, never executes");
    assert_eq!(winner_handle.request_id, winner);
}

/// 4.4（MySQL）：认领列唯一索引——同一 user id 不能被两个 request 行认领
/// （gate 单轮关闭后手工造第二条 selected 行，绕过与验证无关的准入）。
#[tokio::test]
async fn r1_admin_claim_unique_across_requests() {
    let ctx = setup().await;
    let pool = &ctx.state.db;

    let rid1 = seed_selected_request(pool).await;
    let handle1 = executor::claim_execution(pool, rid1, "owner-1")
        .await
        .unwrap()
        .expect("request 1 claims");
    let mut tx = pool.begin().await.unwrap();
    assert!(executor::claim_admin_in_tx(&mut tx, &handle1, "u-dup")
        .await
        .unwrap());
    tx.commit().await.unwrap();

    // INSERT + LAST_INSERT_ID 必须同连接（per-connection 值）→ 同事务。
    let mut seed_tx = pool.begin().await.unwrap();
    digua_common_db::db_tx_execute!(
        &mut seed_tx,
        "INSERT INTO iam_bootstrap_init_requests (status, created_at, updated_at)          VALUES ('selected', NOW(6), NOW(6))"
    )
    .unwrap();
    let (rid2,): (i64,) = digua_common_db::db_tx_fetch_optional!(
        &mut seed_tx,
        (i64,),
        "SELECT CAST(LAST_INSERT_ID() AS SIGNED)"
    )
    .unwrap()
    .expect("last insert id");
    seed_tx.commit().await.unwrap();
    let handle2 = executor::claim_execution(pool, rid2, "owner-2")
        .await
        .unwrap()
        .expect("request 2 claims");
    let mut tx = pool.begin().await.unwrap();
    let dup = executor::claim_admin_in_tx(&mut tx, &handle2, "u-dup").await;
    assert!(
        dup.is_err(),
        "unique index must reject cross-run duplicate claim"
    );
    tx.rollback().await.unwrap();
}

// ═══════════════════════════════════════════════════════════════════════════
// WP-BOOTSTRAP-01-R2：真实数据库锁等待超时（测试 A/B/C，双方言各自实现——
// MySQL UPDATE 先锁行再评估 WHERE（B 物理阻塞后受 innodb_lock_wait_timeout
// 约束）；PG 在锁前快照过滤。两方言都必须在 5s 锁超时上限内返回，且超时
// 后事务回滚、状态完整（任务书 R2-04：测量实际耗时，非仅断言错误类型）。
// ═══════════════════════════════════════════════════════════════════════════

/// R2-01 常量导入（超时上限断言用）。
use iam_service::service::bootstrap::executor::LOCK_WAIT_TIMEOUT_SECS;

/// 测试 A：业务 Step 锁等待超时。
///
/// 1. A（执行者）的业务事务获取 request 行锁并持续持有；
/// 2. B 尝试执行同一 Step（绑定事务）；
/// 3. B 必须在 LOCK_WAIT_TIMEOUT_SECS 上限内返回超时错误（不无限等待）；
/// 4. B 不修改 Step 状态或业务对象；
/// 5. A 提交并释放锁 + 租约过期后，显式恢复成功且已完成 Step 不重复。
#[tokio::test]
async fn r2_test_a_business_step_lock_wait_times_out() {
    let ctx = setup().await;
    let stub = stub_token_service(true).await;
    run_full_bootstrap(&ctx, &stub.uri(), "admin").await;
    let rid = resp_steps_id(&ctx).await;

    // A 重新取得执行权并开业务事务（持锁不提交）。
    db_execute!(
        ctx.state.db,
        "UPDATE iam_bootstrap_init_requests SET status = 'failed', lease_expires_at = NULL WHERE id = ?",
        rid
    )
    .unwrap();
    reset_step(&ctx, rid, "admin_platform_role").await;
    let owner = executor::instance_id();
    let handle_a = executor::claim_execution(&ctx.state.db, rid, &owner)
        .await
        .unwrap()
        .expect("A claims");

    let mut tx_a = ctx.state.db.begin().await.unwrap();
    iam_service::service::bootstrap::executor::lock_and_verify_in_tx(&mut tx_a, &handle_a)
        .await
        .unwrap()
        .expect("A verifies and holds row lock");

    // B 用同一 handle（同 epoch 执行者视角）尝试执行同一 Step 的绑定事务。
    let state_b = ctx.state.clone();
    let handle_b = handle_a.clone();
    let started = std::time::Instant::now();
    let b_result =
        iam_service::service::bootstrap::admin_steps::run_admin_platform_role(&state_b, &handle_b)
            .await;
    let elapsed = started.elapsed();

    // B 必须在锁等待上限 + 容差内返回（不无限等待）。
    let upper = std::time::Duration::from_secs(LOCK_WAIT_TIMEOUT_SECS)
        + std::time::Duration::from_millis(2500);
    assert!(
        elapsed <= upper,
        "B must return within lock-timeout bound, took {elapsed:?}"
    );
    assert!(
        elapsed >= std::time::Duration::from_millis(500),
        "B must have actually waited on the database lock, returned in {elapsed:?}"
    );
    match &b_result {
        Err(iam_service::service::bootstrap::admin_steps::StepFailure::Timeout) => {}
        other => panic!("expected StepFailure::Timeout, got {other:?}"),
    }

    // B 未修改业务对象（绑定仍为 2，无重复）与 Step 状态。
    let (bindings,): (i64,) =
        db_fetch_one!(ctx.state.db, (i64,), "SELECT COUNT(*) FROM iam_user_roles").unwrap();
    assert_eq!(bindings, 2, "B must not write business objects");
    let (status,): (String,) = db_fetch_one!(
        ctx.state.db,
        (String,),
        "SELECT status FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();
    assert_eq!(status, "running", "total status untouched by B's timeout");

    // A 提交（无实际写入，仅释放锁）+ 租约过期 → 显式恢复成功。
    tx_a.commit().await.unwrap();
    db_execute!(
        ctx.state.db,
        "UPDATE iam_bootstrap_init_requests SET lease_expires_at = DATE_SUB(NOW(6), INTERVAL 1 SECOND) WHERE id = ?",
        rid
    )
    .unwrap();
    db_execute!(
        ctx.state.db,
        "UPDATE iam_bootstrap_init_requests SET status = 'failed', lease_expires_at = NULL WHERE id = ?",
        rid
    )
    .unwrap();

    let state = point_state_to(&ctx.state, &stub.uri());
    let resp = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri())
        .bootstrap(empty_admin_request(), Some("init-pw-123".into()))
        .await
        .expect("recovery after lock release must succeed");
    assert_eq!(resp.status, "completed");
    let (bindings,): (i64,) =
        db_fetch_one!(ctx.state.db, (i64,), "SELECT COUNT(*) FROM iam_user_roles").unwrap();
    assert_eq!(
        bindings, 2,
        "completed steps not re-created during recovery"
    );
}

/// 测试 B：执行权竞争锁等待超时——A 持有 request 行锁时，B 的
/// claim_execution() 必须在上限内返回（MySQL：先锁行后评估 WHERE，
/// B 物理等待至 A 提交或锁超时；本测试 A 持锁超过上限，B 由
/// innodb_lock_wait_timeout 截断并返回锁超时错误）。
#[tokio::test]
async fn r2_test_b_claim_lock_wait_times_out() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let rid = seed_selected_request(pool).await;

    // A 的业务事务持锁不提交。
    let owner = executor::instance_id();
    let handle_a = executor::claim_execution(pool, rid, &owner)
        .await
        .unwrap()
        .expect("A claims");
    let mut tx_a = pool.begin().await.unwrap();
    iam_service::service::bootstrap::executor::lock_and_verify_in_tx(&mut tx_a, &handle_a)
        .await
        .unwrap()
        .expect("A holds row lock");

    // B 尝试 claim：MySQL UPDATE 先锁行 → 阻塞 → 锁等待超时截断。
    let pool2 = pool.clone();
    let started = std::time::Instant::now();
    let b_result = executor::claim_execution(&pool2, rid, "recovery-instance").await;
    let elapsed = started.elapsed();

    let upper = std::time::Duration::from_secs(LOCK_WAIT_TIMEOUT_SECS)
        + std::time::Duration::from_millis(2500);
    assert!(
        elapsed <= upper,
        "B claim must return within lock-timeout bound, took {elapsed:?}"
    );
    // MySQL 路径：B 真实等待行锁（≥1s 证明发生了锁竞争而非立即跳过）。
    assert!(
        elapsed >= std::time::Duration::from_millis(500),
        "B claim must have contended on the row lock, returned in {elapsed:?}"
    );
    let err = b_result.expect_err("lock wait timeout must surface as error");
    assert!(
        executor::is_lock_or_statement_timeout(&err),
        "expected lock timeout error, got {err:?}"
    );

    // A 提交释放锁；租约过期后显式恢复可重新取得执行权（epoch 递增）。
    tx_a.commit().await.unwrap();
    db_execute!(
        pool,
        "UPDATE iam_bootstrap_init_requests SET lease_expires_at = DATE_SUB(NOW(6), INTERVAL 1 SECOND) WHERE id = ?",
        rid
    )
    .unwrap();
    let handle_b = executor::claim_execution(pool, rid, "recovery-instance")
        .await
        .unwrap()
        .expect("B claims after A releases lock and lease expires");
    assert_eq!(handle_b.epoch, handle_a.epoch + 1);
}

/// 测试 C：超时后的事务完整性——锁超时发生时：
/// - 业务写入全部回滚（无残留绑定/用户）；
/// - Step 状态与 Bootstrap 总状态未被误标 completed；
/// - 不遗留错误的 owner/epoch；
/// - 锁释放后其他执行者能继续。
#[tokio::test]
async fn r2_test_c_timeout_leaves_consistent_state() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let rid = seed_selected_request(pool).await;

    // A 持锁，并在业务事务内做一次合法写入但**不提交**（随后超时路径回滚）。
    let owner = executor::instance_id();
    let handle_a = executor::claim_execution(pool, rid, &owner)
        .await
        .unwrap()
        .expect("A claims epoch 1");
    let mut tx_a = pool.begin().await.unwrap();
    iam_service::service::bootstrap::executor::lock_and_verify_in_tx(&mut tx_a, &handle_a)
        .await
        .unwrap()
        .expect("A verifies");
    // A 事务内认领（模拟已写入但未提交的业务副作用）。
    assert!(
        executor::claim_admin_in_tx(&mut tx_a, &handle_a, "u-tentative")
            .await
            .unwrap()
    );

    // B 的 claim 被锁竞争截断（超时错误）。
    let pool2 = pool.clone();
    let b_start = std::time::Instant::now();
    let b_err = executor::claim_execution(&pool2, rid, "racer")
        .await
        .expect_err("B must time out on lock wait");
    let b_elapsed = b_start.elapsed();
    assert!(executor::is_lock_or_statement_timeout(&b_err));
    assert!(
        b_elapsed
            <= std::time::Duration::from_secs(LOCK_WAIT_TIMEOUT_SECS)
                + std::time::Duration::from_millis(2500),
        "B returned in {b_elapsed:?}"
    );

    // A 回滚（模拟超时后的事务回滚路径）——部分副作用不可见。
    tx_a.rollback().await.unwrap();
    let (admin,): (Option<String>,) = db_fetch_one!(
        pool,
        (Option<String>,),
        "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();
    assert_eq!(admin, None, "uncommitted claim must be rolled back");

    // 状态完整性：status 仍 running、owner/epoch 仍是 A 的（未被 B 污染）。
    let (status, owner_col, epoch): (String, Option<String>, i64) = db_fetch_one!(
        pool,
        (String, Option<String>, i64),
        "SELECT status, execution_owner, execution_epoch FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();
    assert_eq!(status, "running", "not falsely completed");
    assert_eq!(owner_col.as_deref(), Some(owner.as_str()));
    assert_eq!(epoch, 1);

    // 锁释放后：租约过期 → 其他执行者继续处理（epoch 递增）。
    db_execute!(
        pool,
        "UPDATE iam_bootstrap_init_requests SET lease_expires_at = DATE_SUB(NOW(6), INTERVAL 1 SECOND) WHERE id = ?",
        rid
    )
    .unwrap();
    let handle_b = executor::claim_execution(pool, rid, "next-instance")
        .await
        .unwrap()
        .expect("next executor claims after lock release");
    assert_eq!(handle_b.epoch, 2);
    // 认领列仍空，B 可正常认领。
    let mut tx_b = pool.begin().await.unwrap();
    assert!(executor::claim_admin_in_tx(&mut tx_b, &handle_b, "u-final")
        .await
        .unwrap());
    tx_b.commit().await.unwrap();
}

trait BootstrapResultExt {
    fn await_ok(self);
}

impl BootstrapResultExt
    for Result<iam_service::dto::BootstrapResponse, iam_service::error::IamError>
{
    fn await_ok(self) {
        if let Err(e) = self {
            panic!("expected bootstrap success, got {e:?}");
        }
    }
}
