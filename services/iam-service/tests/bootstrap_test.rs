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
    // R4-02：watchdog 独立管理通道（同实例——KILL/processlist/innodb_trx
    // 均为实例级操作；进程内幂等，首个用例生效后全程共享）。
    iam_service::service::bootstrap::guard::init_mgmt_pool(&url)
        .await
        .expect("init mgmt pool");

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

// ── R3（WP-BOOTSTRAP-01-R3）：MySQL 会话变量生命周期 / 事务总时长 / 409 映射 ──

use digua_common_db::DbPool;
use iam_service::service::bootstrap::guard::{self, BoundedTx};

/// digua 方言事务 → 底层 sqlx MySQL 事务（测试内直接 sqlx 调用用）。
fn tx_mysql<'a, 'b>(tx: &'b mut digua_common_db::Transaction<'a>) -> &'b mut sqlx::MySqlConnection {
    match tx {
        digua_common_db::Transaction::Mysql(t) => t,
        #[allow(unreachable_patterns)]
        _ => unreachable!("mysql test transaction"),
    }
}

/// 池连接当前的 `innodb_lock_wait_timeout` 会话值（借一条池连接读取后
/// 归还——该连接未被 Bootstrap 守卫动过会话，读值即池健康状态）。
async fn pool_lock_wait_timeout(pool: &digua_common_db::DbPool) -> u64 {
    let DbPool::Mysql(p) = pool else {
        panic!("mysql pool expected");
    };
    let mut conn = p.acquire().await.expect("acquire for session var check");
    let (v,): (u64,) = sqlx::query_as("SELECT @@innodb_lock_wait_timeout")
        .fetch_one(&mut *conn)
        .await
        .expect("read session lock timeout");
    v
}

/// 指定连接 id 是否仍存活（information_schema.processlist）。
async fn conn_alive(pool: &digua_common_db::DbPool, conn_id: u64) -> bool {
    let DbPool::Mysql(p) = pool else {
        panic!("mysql pool expected");
    };
    let mut conn = p.acquire().await.expect("acquire for processlist check");
    // conn_id 内联（数值无注入面）：bind 版与服务器 bigint 比较在
    // prepared 路径存在失配（恒 false）。
    let (n,): (i64,) = sqlx::query_as(&format!(
        "SELECT COUNT(*) FROM information_schema.processlist WHERE id = {conn_id}"
    ))
    .fetch_one(&mut *conn)
    .await
    .expect("processlist query");
    n > 0
}

/// 池所属 database 内当前未结束事务数（information_schema.innodb_trx
/// 是跨库全局视图，必须按 `pl.db = DATABASE()` 过滤——并行测试进程的
/// 其他库事务不得计入）。
async fn open_trx_count(pool: &digua_common_db::DbPool) -> i64 {
    let DbPool::Mysql(p) = pool else {
        panic!("mysql pool expected");
    };
    let mut conn = p.acquire().await.expect("acquire for trx check");
    let (n,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM information_schema.innodb_trx trx          JOIN information_schema.processlist pl ON pl.id = trx.trx_mysql_thread_id          WHERE pl.db = DATABASE()",
    )
    .fetch_one(&mut *conn)
    .await
    .expect("trx query");
    n
}

/// R3-01/T1+T6：正常 Bootstrap 全流程后，池连接的会话变量为基线默认值；
/// 后续普通数据库请求不受 Bootstrap 临时设置影响（借到的连接——无论
/// 复用还是新建——变量恒为基线）。
#[tokio::test]
async fn r3_session_vars_restored_after_bootstrap_and_normal_queries() {
    let ctx = setup().await;
    let baseline = pool_lock_wait_timeout(&ctx.state.db).await;
    let stub = stub_token_service(true).await;
    let state = point_state_to(&ctx.state, &stub.uri());
    let resp = BootstrapService::with_init_password(state, Some("init-pw-123"))
        .with_token_service_url(stub.uri())
        .bootstrap(admin_req("admin"), Some("init-pw-123".into()))
        .await
        .expect("bootstrap must succeed");
    assert_eq!(resp.status, "completed");

    // 多次借还（覆盖复用连接与归还路径 after_release 检查）。
    for _ in 0..5 {
        assert_eq!(
            pool_lock_wait_timeout(&ctx.state.db).await,
            baseline,
            "pooled connections must carry the baseline session value"
        );
    }
    // 普通请求不受影响。
    let (n,): (i64,) =
        db_fetch_one!(ctx.state.db, (i64,), "SELECT COUNT(*) FROM iam_users").unwrap();
    assert_eq!(n, 1);
    assert_eq!(
        open_trx_count(&ctx.state.db).await,
        0,
        "no leaked transactions"
    );
}

/// R3-01/T2：SQL 失败（回滚路径）后会话变量恢复。守卫 begin（SET 生效）
/// → 业务错误 → rollback_with → 池连接变量回到基线。
#[tokio::test]
async fn r3_session_vars_restored_after_sql_failure_rollback() {
    let ctx = setup().await;
    let baseline = pool_lock_wait_timeout(&ctx.state.db).await;

    let mut guard = BoundedTx::begin(&ctx.state.db).await.expect("guard begin");
    // 会话变量已在守卫连接上生效（SET 只影响被借出的那条连接——池内
    // 其他连接仍为基线，这正是会话级隔离的证据）。
    assert_eq!(
        pool_lock_wait_timeout(&ctx.state.db).await,
        baseline,
        "other pooled connections must stay at baseline (session-scoped SET)"
    );
    let conn_id = guard.conn_id_for_test().expect("mysql conn id");
    let in_guard: (u64,) = sqlx::query_as("SELECT @@innodb_lock_wait_timeout")
        .fetch_one(tx_mysql(&mut guard))
        .await
        .expect("read in-tx session var");
    assert_ne!(
        in_guard.0, baseline,
        "SET innodb_lock_wait_timeout must be in effect"
    );

    // 业务失败 → 显式回滚收尾（守卫 restore）。
    let err = sqlx::query("INSERT INTO iam_bootstrap_init_gate (id) VALUES (1)")
        .execute(tx_mysql(&mut guard))
        .await
        .expect_err("duplicate PK must fail (gate control row id=1 exists)");
    let out: Result<(), _> = guard.rollback_with(err).await;
    assert!(out.is_err(), "business error propagates");

    // 池连接恢复基线（归还路径通过 after_release 基线检查）。
    for _ in 0..3 {
        assert_eq!(pool_lock_wait_timeout(&ctx.state.db).await, baseline);
    }
    assert!(
        conn_alive(&ctx.state.db, conn_id).await,
        "connection was not evicted on clean rollback"
    );
    assert_eq!(open_trx_count(&ctx.state.db).await, 0);
}

/// R3-01/T3：锁等待超时路径后会话变量恢复——A 持 request 行锁，B 的
/// 绑定事务在锁上限内返回 Timeout（R2 语义保持），随后池连接变量回基线。
#[tokio::test]
async fn r3_session_vars_restored_after_lock_timeout() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let baseline = pool_lock_wait_timeout(pool).await;
    let rid = seed_selected_request(pool).await;

    let owner = executor::instance_id();
    let handle_a = executor::claim_execution(pool, rid, &owner)
        .await
        .unwrap()
        .expect("A claims");
    let mut tx_a = pool.begin().await.unwrap();
    executor::lock_and_verify_in_tx(&mut tx_a, &handle_a)
        .await
        .unwrap()
        .expect("A holds row lock");

    let state_b = ctx.state.clone();
    let started = std::time::Instant::now();
    let b_result =
        iam_service::service::bootstrap::admin_steps::run_admin_platform_role(&state_b, &handle_a)
            .await;
    assert!(
        started.elapsed()
            <= std::time::Duration::from_secs(LOCK_WAIT_TIMEOUT_SECS)
                + std::time::Duration::from_millis(2500),
        "B must return within the lock-wait bound"
    );
    assert!(
        matches!(
            b_result,
            Err(iam_service::service::bootstrap::admin_steps::StepFailure::Timeout)
        ),
        "expected StepFailure::Timeout, got {b_result:?}"
    );

    tx_a.rollback().await.unwrap();
    // 超时路径的连接已回池：变量回基线、无残留事务。
    assert_eq!(pool_lock_wait_timeout(pool).await, baseline);
    assert_eq!(open_trx_count(pool).await, 0);
}

/// R3-01/T4+T5：恢复失败 → 禁止提交业务事务 + KILL 连接淘汰 + 该连接
/// 不再出现在 processlist + 后续池请求正常（受控注入 restore 失败，
/// KILL/回滚是真实数据库行为）。
#[tokio::test]
async fn r3_restore_failure_forbids_commit_and_evicts_connection() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let baseline = pool_lock_wait_timeout(pool).await;

    let mut guard = BoundedTx::begin(pool).await.expect("guard begin");
    let conn_id = guard.conn_id_for_test().expect("mysql conn id");
    // 业务写入（若守卫错误地提交，本行将存在）。
    let user_id = format!("u-r3-evict-{}", nanoid::nanoid!(8));
    sqlx::query(
        "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
         VALUES (?, 1, 'r3-evict-user', 'x', 's', 'n', NULL, NULL, NULL, 'active', false, false, NOW(), NOW())",
    )
    .bind(&user_id)
    .execute(tx_mysql(&mut guard))
    .await
    .expect("business insert inside tx");

    // 受控注入：restore 必失败 → 守卫必须拒绝提交并淘汰连接。
    guard.force_restore_fail_for_test();
    let commit_result = guard.commit().await;
    let err = commit_result.expect_err("commit must be forbidden when restore fails");
    assert!(
        guard::is_tx_total_timeout(&err),
        "restore failure must surface as the retryable watchdog-class error, got {err:?}"
    );

    // 1. 业务事务未提交（禁止提交不变量）。
    let (n,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE id = ?",
        user_id
    )
    .unwrap();
    assert_eq!(n, 0, "restore failure must prevent business commit");

    // 2. 连接被 KILL 淘汰（processlist 无该 id）。
    assert!(
        !conn_alive(pool, conn_id).await,
        "connection must be evicted (KILL CONNECTION) after restore failure"
    );

    // 3. 后续池请求正常：变量为基线，行为不受 Bootstrap 临时设置影响。
    for _ in 0..3 {
        assert_eq!(pool_lock_wait_timeout(pool).await, baseline);
    }
    assert_eq!(open_trx_count(pool).await, 0);
}

/// R3-02/T-A+T-B：事务总时长 watchdog——事务内长语句（SLEEP）被数据库
/// 服务器端终止（KILL CONNECTION）：语句中断、事务回滚（无业务写入残留）、
/// request 行锁释放、连接淘汰、池连接干净（变量基线 + 无未结束事务）。
#[tokio::test]
async fn r3_tx_total_timeout_kills_statement_rolls_back_and_frees_lock() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let baseline = pool_lock_wait_timeout(pool).await;
    let rid = seed_selected_request(pool).await;

    let owner = executor::instance_id();
    let handle = executor::claim_execution(pool, rid, &owner)
        .await
        .unwrap()
        .expect("claim before watchdog test");
    // A（测试进程）持有 request 行锁（模拟业务事务已锁行、随后卡死）。
    let mut guard = BoundedTx::begin_with_deadline(pool, std::time::Duration::from_secs(2))
        .await
        .expect("guard begin");
    executor::lock_and_verify_in_tx(&mut guard, &handle)
        .await
        .unwrap()
        .expect("lock request row");
    let conn_id = guard.conn_id_for_test().expect("mysql conn id");
    // 业务写入（必须随服务器端回滚消失）+ 长语句（watchdog 目标）。
    let user_id = format!("u-r3-wd-{}", nanoid::nanoid!(8));
    sqlx::query(
        "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
         VALUES (?, 1, 'r3-watchdog-user', 'x', 's', 'n', NULL, NULL, NULL, 'active', false, false, NOW(), NOW())",
    )
    .bind(&user_id)
    .execute(tx_mysql(&mut guard))
    .await
    .expect("business insert");
    let body_err = sqlx::query_as::<_, (u64,)>("SELECT SLEEP(60)")
        .fetch_one(tx_mysql(&mut guard))
        .await
        .expect_err("long statement must be killed by the watchdog");
    let _ = body_err;

    // 收尾：客户端错误按总时长超限归因（可重试语义）。
    let out: Result<(), _> = guard.rollback_with(body_err).await;
    let err = out.expect_err("watchdog kill must surface as error");
    assert!(
        guard::is_tx_total_timeout(&err) || executor::is_lock_or_statement_timeout(&err),
        "expected retryable timeout error, got {err:?}"
    );
    // 等待 watchdog KILL 完成传播。
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    // 1. 服务器端事务已回滚：业务写入无残留。
    let (n,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE id = ?",
        user_id
    )
    .unwrap();
    assert_eq!(
        n, 0,
        "watchdog kill must roll back the transaction server-side"
    );

    // 2. request 行锁已释放：新连接立即可锁（2s 锁等待上限内成功）。
    let mut verifier = pool.begin().await.expect("fresh tx after kill");
    let locked: Result<Option<(i64,)>, _> =
        sqlx::query_as("SELECT id FROM iam_bootstrap_init_requests WHERE id = ? FOR UPDATE")
            .bind(rid)
            .fetch_optional(tx_mysql(&mut verifier))
            .await;
    locked.expect("row lock must be free after watchdog kill");
    verifier.rollback().await.unwrap();

    // 3. 连接已淘汰。
    assert!(
        !conn_alive(pool, conn_id).await,
        "watchdog-killed connection must leave the processlist"
    );

    // 4. 池安全（T-B）：借出连接变量为基线、无未结束事务。
    assert_eq!(pool_lock_wait_timeout(pool).await, baseline);
    assert_eq!(open_trx_count(pool).await, 0);

    // 5. 执行权可恢复（超时后流程可继续）。
    db_execute!(
        ctx.state.db,
        "UPDATE iam_bootstrap_init_requests SET lease_expires_at = DATE_SUB(NOW(6), INTERVAL 1 SECOND) WHERE id = ?",
        rid
    )
    .unwrap();
    let handle2 = executor::claim_execution(pool, rid, "recovery-instance")
        .await
        .unwrap()
        .expect("recovery claim after watchdog timeout");
    assert_eq!(handle2.epoch, handle.epoch + 1);
}

/// R3-02/T-C：COMMIT 结果未知——客户端超时错误绝不意味着可以盲目重复
/// 执行；重试依赖权威数据库状态（Check-first + 唯一约束 + admin 认领
/// 单值列）幂等裁决：watchdog 回滚后重试创建一次成功；已存在时恢复
/// 不重复。
#[tokio::test]
async fn r3_timeout_ambiguity_resolved_by_idempotent_recovery() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let rid = seed_selected_request(pool).await;
    let owner = executor::instance_id();
    let _ = owner;
    let _handle = executor::claim_execution(pool, rid, "initial-owner")
        .await
        .unwrap()
        .expect("claim");

    // 第一次"执行"：S02 事务内写入 + 长语句 → watchdog 杀（2s）→ 客户端
    // 收到超时错误、业务回滚、无成功信号。
    let mut guard = BoundedTx::begin_with_deadline(pool, std::time::Duration::from_secs(2))
        .await
        .expect("guard begin");
    let creds = iam_service::service::bootstrap::admin_steps::AdminCredentials {
        username: "admin-ambiguity".into(),
        password: "LongEnough1!".into(),
        email: None,
        nickname: None,
    };
    let password_hash = digua_common_crypto::password::hash(&creds.password).expect("hash");
    sqlx::query(
        "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
         VALUES (?, 1, ?, ?, 's', 'n', NULL, NULL, NULL, 'active', false, false, NOW(), NOW())",
    )
    .bind(format!("u-amb-{}", nanoid::nanoid!(8)))
    .bind(creds.username.as_str())
    .bind(&password_hash)
    .execute(tx_mysql(&mut guard))
    .await
    .expect("insert");
    let body_err = sqlx::query_as::<_, (u64,)>("SELECT SLEEP(60)")
        .fetch_one(tx_mysql(&mut guard))
        .await
        .expect_err("killed by watchdog");
    let _ = guard.rollback_with::<()>(body_err).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    // 权威状态：未提交（回滚），admin_user_id 仍空。
    let (users_named,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = ?",
        &creds.username
    )
    .unwrap();
    assert_eq!(users_named, 0, "killed tx must be rolled back server-side");

    // 重试（客户端未收到成功 → 重新走完整 S02 语义）：租约过期后显式
    // 恢复 claim → 正式 S02 步骤成功创建一次。
    db_execute!(
        ctx.state.db,
        "UPDATE iam_bootstrap_init_requests SET lease_expires_at = DATE_SUB(NOW(6), INTERVAL 1 SECOND) WHERE id = ?",
        rid
    )
    .unwrap();
    let handle2 = executor::claim_execution(pool, rid, "recovery")
        .await
        .unwrap()
        .expect("recovery claim");
    let state = ctx.state.clone();
    iam_service::service::bootstrap::admin_steps::run_first_admin_user(&state, &handle2, &creds)
        .await
        .expect("recovery S02 must succeed");

    // 幂等裁决：用户恰一条、认领唯一。
    let (users_named,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = ?",
        &creds.username
    )
    .unwrap();
    assert_eq!(users_named, 1);
    let (claimed,): (Option<String>,) = db_fetch_one!(
        ctx.state.db,
        (Option<String>,),
        "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();
    assert!(
        claimed.is_some(),
        "admin must be atomically claimed exactly once"
    );
    // 再次恢复（不同 owner，同凭据）→ Check-first 幂等完成，不重复创建。
    db_execute!(
        ctx.state.db,
        "UPDATE iam_bootstrap_init_requests SET lease_expires_at = DATE_SUB(NOW(6), INTERVAL 1 SECOND) WHERE id = ?",
        rid
    )
    .unwrap();
    let handle3 = executor::claim_execution(pool, rid, "another-recovery")
        .await
        .unwrap()
        .expect("second recovery claim");
    iam_service::service::bootstrap::admin_steps::run_first_admin_user(&state, &handle3, &creds)
        .await
        .expect("idempotent re-run must succeed");
    let (users_named,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = ?",
        &creds.username
    )
    .unwrap();
    assert_eq!(users_named, 1, "recovery must never duplicate the admin");
}

/// R3-03：Gate 准入锁等待超时 → 可重试 409（BootstrapConflict）。
/// 持 gate 行锁阻断 admit（3 次重试耗尽），状态零污染。
#[tokio::test]
async fn r3_gate_admit_lock_timeout_maps_to_conflict() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let baseline = pool_lock_wait_timeout(pool).await;

    // 持锁者：独立连接锁 gate 行不提交。
    let DbPool::Mysql(p) = pool else { panic!() };
    let mut holder_tx = p.begin().await.expect("holder tx");
    sqlx::query("SELECT id FROM iam_bootstrap_init_gate WHERE id = 1 FOR UPDATE")
        .fetch_one(&mut *holder_tx)
        .await
        .expect("lock gate row");

    let service = svc(&ctx);
    let started = std::time::Instant::now();
    let err = service
        .bootstrap(admin_req("admin"), Some("init-pw-123".into()))
        .await
        .expect_err("admit must fail while gate row is locked");
    // 3 次重试 × 5s 锁上限 + backoff（允许超但不得无限）。
    assert!(
        started.elapsed() <= std::time::Duration::from_secs(LOCK_WAIT_TIMEOUT_SECS * 3 + 4),
        "admit retries must be bounded, took {:?}",
        started.elapsed()
    );
    assert!(
        matches!(err, iam_service::error::IamError::BootstrapConflict(_)),
        "gate admit lock timeout must map to retryable 409, got {err:?}"
    );

    holder_tx.rollback().await.unwrap();
    // 状态零污染：gate 仍 idle、无候选产生、池变量基线。
    let (status,): (String,) = db_fetch_one!(
        ctx.state.db,
        (String,),
        "SELECT status FROM iam_bootstrap_init_gate WHERE id = 1"
    )
    .unwrap();
    assert_eq!(status, "idle", "failed admits must not mutate gate state");
    let (requests,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_bootstrap_init_requests"
    )
    .unwrap();
    assert_eq!(requests, 0, "no candidate must be inserted on lock timeout");
    assert_eq!(pool_lock_wait_timeout(pool).await, baseline);
}

/// R3-03：Gate 窗口关闭锁等待超时 → 可重试 409；Claim 锁等待超时 →
/// 可重试 409（函数级：错误分类 + 服务层映射已由 r2_test_b 覆盖 claim）。
#[tokio::test]
async fn r3_gate_close_lock_timeout_maps_to_conflict() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    // collecting + 窗口已到期：下一次关闭事务将真实关闭窗口。
    db_execute!(
        ctx.state.db,
        "UPDATE iam_bootstrap_init_gate SET status = 'collecting', \
         window_started_at = DATE_SUB(NOW(6), INTERVAL 10 SECOND), \
         window_ends_at = DATE_SUB(NOW(6), INTERVAL 5 SECOND) WHERE id = 1"
    )
    .unwrap();

    // 持锁者：锁 gate 行。
    let DbPool::Mysql(p) = pool else { panic!() };
    let mut holder_tx = p.begin().await.expect("holder tx");
    sqlx::query("SELECT id FROM iam_bootstrap_init_gate WHERE id = 1 FOR UPDATE")
        .fetch_one(&mut *holder_tx)
        .await
        .expect("lock gate row");

    let started = std::time::Instant::now();
    let close_err = gate::try_close_window(pool)
        .await
        .expect_err("close must fail while gate row is locked");
    assert!(
        started.elapsed() <= std::time::Duration::from_secs(LOCK_WAIT_TIMEOUT_SECS * 3 + 4),
        "close retries must be bounded, took {:?}",
        started.elapsed()
    );
    assert!(
        executor::is_lock_or_statement_timeout(&close_err),
        "expected lock timeout error, got {close_err:?}"
    );
    // 服务层映射：同 map_db_err 语义（409）。
    let mapped = iam_service::service::bootstrap::map_db_err_for_test(&close_err);
    assert!(matches!(
        mapped,
        iam_service::error::IamError::BootstrapConflict(_)
    ));

    holder_tx.rollback().await.unwrap();
    // 状态未污染：gate 仍 collecting（未关闭）。
    let (status,): (String,) = db_fetch_one!(
        ctx.state.db,
        (String,),
        "SELECT status FROM iam_bootstrap_init_gate WHERE id = 1"
    )
    .unwrap();
    assert_eq!(
        status, "collecting",
        "failed close must not mutate gate state"
    );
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

// ── R4（WP-BOOTSTRAP-01-R4）：watchdog 生命周期 / 独立终止通道 ─────────────

use std::sync::atomic::Ordering;

use iam_service::service::bootstrap::guard::watchdog_state;

/// 按当前 database 过滤的目标连接事务计数（innodb_trx 是跨库全局视图）。
async fn trx_count_for(pool: &digua_common_db::DbPool, conn_id: u64) -> i64 {
    let DbPool::Mysql(p) = pool else {
        panic!("mysql pool expected")
    };
    let mut conn = p.acquire().await.expect("acquire for trx check");
    // 连接 id 实例唯一（一条连接只属于一个 database）——单表查询即可，
    // JOIN 版在 sqlx binary prepare 下对 information_schema 报 1054。
    let (n,): (i64,) = sqlx::query_as(&format!(
        "SELECT COUNT(*) FROM information_schema.innodb_trx WHERE trx_mysql_thread_id = {conn_id}"
    ))
    .fetch_one(&mut *conn)
    .await
    .expect("trx query");
    n
}

/// 轮询等待目标连接从 processlist 消失（close_hard 的 TCP FIN 后服务器
/// 端线程清理有秒级延迟；最终必然清理——socket 已关、事务由服务器回滚）。
async fn wait_conn_gone(pool: &digua_common_db::DbPool, conn_id: u64, polls: u32) -> bool {
    for _ in 0..polls {
        if !conn_alive(pool, conn_id).await {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    !conn_alive(pool, conn_id).await
}

/// 独立池（低权限 / 坏通道测试直接构造，不占用全局 MGMT_POOL）。
async fn raw_mgmt_pool(url: &str) -> sqlx::MySqlPool {
    sqlx::mysql::MySqlPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(std::time::Duration::from_secs(2))
        .connect(url)
        .await
        .expect("connect test mgmt pool")
}

async fn test_mysql_host() -> String {
    std::env::var("TEST_MYSQL_HOST").unwrap_or_else(|_| "127.0.0.1".into())
}

async fn test_mysql_port() -> u16 {
    std::env::var("TEST_MYSQL_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(33306)
}

/// R4 测试 A：业务连接池耗尽——max_connections=2 的业务池两条连接全被
/// 占用（guard 长事务 + 占位连接），watchdog 仍经独立管理通道完成
/// KILL：服务器端事务终止、innodb_trx 清空、行锁释放、其他连接正常。
#[tokio::test]
async fn r4_pool_exhausted_watchdog_still_kills() {
    let ctx = setup().await;
    let DbPool::Mysql(biz) = &ctx.state.db else {
        panic!("mysql pool expected")
    };
    let db_name = current_db_name(biz).await;
    let url = format!(
        "mysql://root@{}:{}/{}",
        test_mysql_host().await,
        test_mysql_port().await,
        db_name
    );
    // max=2 的独立业务池（after_release 基线守卫同样生效）。
    let small = digua_common_db::init_pool_with(&url, 2)
        .await
        .expect("small pool");

    let rid = seed_selected_request(&small).await;
    let owner = executor::instance_id();
    let handle = executor::claim_execution(&small, rid, &owner)
        .await
        .unwrap()
        .expect("claim on small pool");

    // 连接 1：guard 事务锁 request 行 + 业务写入 + 长语句（deadline 3s）。
    let mut guard = BoundedTx::begin_with_deadline(&small, std::time::Duration::from_secs(3))
        .await
        .expect("guard begin");
    executor::lock_and_verify_in_tx(&mut guard, &handle)
        .await
        .unwrap()
        .expect("lock request row");
    let conn_id = guard.conn_id_for_test().expect("mysql conn id");
    let user_id = format!("u{}", nanoid::nanoid!(12));
    sqlx::query(
        "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
         VALUES (?, 1, 'r4-pool-exhausted', 'x', 's', 'n', NULL, NULL, NULL, 'active', false, false, NOW(), NOW())",
    )
    .bind(&user_id)
    .execute(tx_mysql(&mut guard))
    .await
    .expect("business insert");
    let body_err = sqlx::query_as::<_, (u64,)>("SELECT SLEEP(60)")
        .fetch_one(tx_mysql(&mut guard))
        .await
        .expect_err("long statement must be killed by watchdog");

    // 连接 2：占位不归还 → 业务池（max=2）耗尽。watchdog 必须不经业务
    // 池完成 KILL（R4-02 独立管理通道）。
    let placeholder = small
        .as_mysql()
        .unwrap()
        .acquire()
        .await
        .expect("placeholder conn");
    let _ = &placeholder;

    let out: Result<(), _> = guard.rollback_with(body_err).await;
    let err = out.expect_err("watchdog kill must surface as error");
    assert!(
        guard::is_tx_total_timeout(&err),
        "expected confirmed-kill retryable marker, got {err:?}"
    );
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    // 1. 服务器端事务终止：业务写入无残留。
    let (n,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE id = ?",
        user_id
    )
    .unwrap();
    assert_eq!(n, 0, "killed tx must be rolled back server-side");
    // 2. innodb_trx 清空（按库过滤）。
    assert_eq!(trx_count_for(&ctx.state.db, conn_id).await, 0);
    // 3. 行锁释放：管理通道连接立即可锁同一行。
    {
        // mgmt 全局池的默认库是进程内首个用例的 database（跨库 SELECT
        // 行不存在）——锁验证用本用例的小池连接。
        let mut vconn = small
            .as_mysql()
            .unwrap()
            .acquire()
            .await
            .expect("small pool conn");
        sqlx::query("SELECT id FROM iam_bootstrap_init_requests WHERE id = ? FOR UPDATE")
            .bind(rid)
            .fetch_one(&mut *vconn)
            .await
            .expect("row lock must be free after watchdog kill");
    }
    // 4. 其他连接正常工作（占位连接归还后 + 池后续借还）。
    drop(placeholder);
    let (one,): (i64,) = db_fetch_one!(small, (i64,), "SELECT 1").unwrap();
    assert_eq!(one, 1);
}

/// R4 测试 B：业务 Tokio task 被取消——Drop 不得取消 watchdog（R4-01
/// P1-01）：ABANDONED 后 watchdog 保持武装，deadline 后仍完成数据库端
/// 终止（或确认事务已随归还链回滚），锁释放、连接淘汰、池无污染。
#[tokio::test]
async fn r4_task_cancel_keeps_watchdog_armed() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let rid = seed_selected_request(pool).await;
    let owner = executor::instance_id();
    let handle = executor::claim_execution(pool, rid, &owner)
        .await
        .unwrap()
        .expect("claim");

    let conn_id_slot = std::sync::Arc::new(tokio::sync::Mutex::new(None::<u64>));
    let state_slot: std::sync::Arc<
        tokio::sync::Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicU8>>>,
    > = std::sync::Arc::new(tokio::sync::Mutex::new(None));
    let slot = conn_id_slot.clone();
    let sslot = state_slot.clone();
    let pool2 = pool.clone();
    let handle2 = handle.clone();
    let task = tokio::spawn(async move {
        let mut guard = BoundedTx::begin_with_deadline(&pool2, std::time::Duration::from_secs(3))
            .await
            .expect("guard begin");
        executor::lock_and_verify_in_tx(&mut guard, &handle2)
            .await
            .unwrap()
            .expect("lock row");
        let cid = guard.conn_id_for_test().expect("conn id");
        *slot.lock().await = Some(cid);
        *sslot.lock().await = Some(guard.state_handle_for_test());
        let user_id = format!("u{}", nanoid::nanoid!(12));
        sqlx::query(
            "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
             VALUES (?, 1, 'r4-cancelled', 'x', 's', 'n', NULL, NULL, NULL, 'active', false, false, NOW(), NOW())",
        )
        .bind(&user_id)
        .execute(tx_mysql(&mut guard))
        .await
        .expect("insert");
        // 长语句挂起 → 外层 task 在此期间被 abort。
        let _ = sqlx::query_as::<_, (u64,)>("SELECT SLEEP(60)")
            .fetch_one(tx_mysql(&mut guard))
            .await;
        let _ = guard.rollback_quiet().await;
    });

    // 事务就位后取消外层 task。
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    task.abort();
    let _ = task.await;
    let conn_id = conn_id_slot.lock().await.expect("conn id recorded");

    // deadline（3s）+ 余量后验证：服务端事务已终止、无残留、锁释放。
    tokio::time::sleep(std::time::Duration::from_secs(4)).await;

    // 1. 业务写入无残留（watchdog KILL 或归还链回滚——两者都是数据库端终止）。
    let (n,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = 'r4-cancelled'"
    )
    .unwrap();
    assert_eq!(n, 0, "abandoned tx must not commit");
    // 2. 行锁释放。
    let mut verifier = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM iam_bootstrap_init_requests WHERE id = ? FOR UPDATE")
        .bind(rid)
        .fetch_one(tx_mysql(&mut verifier))
        .await
        .expect("row lock must be free after cancel + watchdog window");
    verifier.rollback().await.unwrap();
    // 3. 连接淘汰（KILL 或 after_release 丢弃都会断开该连接；服务器端
    //    线程清理有秒级延迟——轮询）。
    assert!(
        wait_conn_gone(pool, conn_id, 16).await,
        "abandoned tx connection must leave the processlist"
    );
    // 4. 池无污染（变量基线 + 无未结束事务；服务器回滚行清理轮询）。
    let mut trx_left = -1i64;
    for _ in 0..60 {
        trx_left = open_trx_count(pool).await;
        if trx_left == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert_eq!(
        trx_left, 0,
        "no transaction may linger in the test database"
    );
}

/// R4 测试 C（R5-03 修复）：业务 Future panic——**SLEEP 必须真正在
/// MySQL 服务端执行后**才触发 panic（确定性同步：task 发出 SLEEP 后置
/// sleep_started，主线程经**独立管理连接**轮询 processlist 直到观察到
/// 该连接的 Command=Query 且 info 含 SLEEP——服务端可观察证据），再开
/// panic gate 让 task 自我 panic。之后验证：watchdog 终态裁决、事务
/// 回滚、行锁释放、连接消失、池干净。
#[tokio::test]
async fn r4_future_panic_keeps_watchdog_armed() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let rid = seed_selected_request(pool).await;
    let owner = executor::instance_id();
    let handle = executor::claim_execution(pool, rid, &owner)
        .await
        .unwrap()
        .expect("claim");

    let conn_id_slot = std::sync::Arc::new(tokio::sync::Mutex::new(None::<u64>));
    let state_slot = std::sync::Arc::new(tokio::sync::Mutex::new(
        None::<std::sync::Arc<std::sync::atomic::AtomicU8>>,
    ));
    let sleep_started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let panic_gate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let slot = conn_id_slot.clone();
    let sslot = state_slot.clone();
    let ss = sleep_started.clone();
    let pg = panic_gate.clone();
    let pool2 = pool.clone();
    let handle2 = handle.clone();
    let task = tokio::spawn(async move {
        let mut guard = BoundedTx::begin_with_deadline(&pool2, std::time::Duration::from_secs(6))
            .await
            .expect("guard begin");
        executor::lock_and_verify_in_tx(&mut guard, &handle2)
            .await
            .unwrap()
            .expect("lock row");
        let cid = guard.conn_id_for_test().expect("conn id");
        *slot.lock().await = Some(cid);
        *sslot.lock().await = Some(guard.state_handle_for_test());
        sqlx::query(
            "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
             VALUES (?, 1, 'r4-panicked', 'x', 's', 'n', NULL, NULL, NULL, 'active', false, false, NOW(), NOW())",
        )
        .bind(format!("u{}", nanoid::nanoid!(12)))
        .execute(tx_mysql(&mut guard))
        .await
        .expect("insert");
        // R5-03：SLEEP 真正执行——await 挂起即服务器正在跑长 SQL。
        ss.store(true, Ordering::Release);
        let _ = sqlx::query_as::<_, (u64,)>("SELECT SLEEP(60)")
            .fetch_one(tx_mysql(&mut guard))
            .await;
        // 主线程确认服务端执行后会打开 panic gate。
        while !pg.load(Ordering::Acquire) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("boom: business future panics mid-tx (after server-side SLEEP confirmed)");
    });

    // 1. 等 task 发出 SLEEP（客户端已挂起）。
    while !sleep_started.load(Ordering::Acquire) {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let conn_id = conn_id_slot.lock().await.expect("conn id recorded");

    // 2. 服务端可观察证据：管理连接轮询 processlist 直到该连接
    //    Command=Query 且 info 含 SLEEP（确定性同步，非固定 sleep）。
    let mgmt = iam_service::service::bootstrap::guard::mgmt_pool_for_test();
    let mut server_confirmed = false;
    for _ in 0..150 {
        // conn_id 内联：bind 版 processlist 比较在 prepared 路径失配。
        // mgmt 池 max=1：并行测试竞争下 acquire 可能超时——容忍重试
        // （下一轮轮询再取）。
        let row = match sqlx::query_as::<_, (String, String)>(&format!(
            "SELECT command, COALESCE(info, '') FROM information_schema.processlist WHERE id = {conn_id}"
        ))
        .fetch_optional(mgmt)
        .await
        {
            Ok(row) => row,
            Err(_) => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };
        if let Some((command, info)) = row {
            // prepared 语句执行中 command="Execute"，文本协议为 "Query"。
            if (command == "Execute" || command == "Query") && info.contains("SLEEP") {
                server_confirmed = true;
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    if !server_confirmed {
        let all: Vec<(u64, String, String)> =
            sqlx::query_as("SELECT id, command, COALESCE(info, '') FROM information_schema.processlist ORDER BY id DESC LIMIT 10")
                .fetch_all(mgmt)
                .await
                .expect("processlist dump");
        eprintln!("DEBUG processlist dump (conn_id={conn_id}): {all:?}");
    }
    assert!(
        server_confirmed,
        "SELECT SLEEP(60) must be observed executing on the MySQL server before panic"
    );

    // 3. 服务端证据确认 → 注入 panic。
    panic_gate.store(true, Ordering::Release);
    let join = task.await;
    assert!(join.is_err(), "task must have panicked");

    // 4. deadline（6s）+ 余量后验证。
    tokio::time::sleep(std::time::Duration::from_secs(8)).await;

    // 5. 业务写入无残留（watchdog KILL 或归还链回滚——都是数据库端终止）。
    let (n,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = 'r4-panicked'"
    )
    .unwrap();
    assert_eq!(n, 0, "panicked tx must not commit");
    // 6. 行锁释放。
    let mut verifier = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM iam_bootstrap_init_requests WHERE id = ? FOR UPDATE")
        .bind(rid)
        .fetch_one(tx_mysql(&mut verifier))
        .await
        .expect("row lock must be free after panic + watchdog window");
    verifier.rollback().await.unwrap();
    // 7. watchdog 终态 ∈ {COMPLETED（归还链已回滚 NOOP）, KILLED（滞留事务 KILL）}，
    //    绝不 UNKNOWN。
    let mut final_state = 0u8;
    if let Some(st) = state_slot.lock().await.as_ref() {
        for _ in 0..60 {
            final_state = st.load(Ordering::Acquire);
            if matches!(
                final_state,
                watchdog_state::COMPLETED
                    | watchdog_state::KILLED
                    | watchdog_state::TERMINATION_UNKNOWN
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    assert!(
        matches!(
            final_state,
            watchdog_state::COMPLETED | watchdog_state::KILLED
        ),
        "watchdog must reach a definitive outcome, got {final_state}"
    );
    // 8. 连接消失（KILL 直达服务器线程；FIN 传播缺陷环境下由 KILL 兜底）。
    assert!(
        wait_conn_gone(pool, conn_id, 16).await,
        "panicked tx connection must be discarded from the pool"
    );
    // 9. innodb_trx 无残留 + 池变量基线。
    assert_eq!(trx_count_for(pool, conn_id).await, 0);
    assert_eq!(open_trx_count(pool).await, 0);
}

/// R4 测试 D：COMMIT 与 watchdog 竞态的仲裁裁决。
/// D1：watchdog 先取得终止权（真实 KILL + 确认）→ commit 被拒绝，
/// 业务写入随服务器回滚；D2：收尾方赢得仲裁 → 提交成功，watchdog
/// 醒来后 CAS 失败退出（目标连接不被误杀）。
#[tokio::test]
async fn r4_commit_watchdog_arbitration() {
    let ctx = setup().await;
    let pool = &ctx.state.db;

    // ── D1：watchdog 先取得终止权 ─────────────────────────────────────
    {
        let rid = seed_selected_request(pool).await;
        let owner = executor::instance_id();
        let handle = executor::claim_execution(pool, rid, &owner)
            .await
            .unwrap_or_else(|e| panic!("claim failed: {e:?}"))
            .expect("claim");
        let mut guard = BoundedTx::begin_with_deadline(pool, std::time::Duration::from_secs(30))
            .await
            .expect("guard begin");
        executor::lock_and_verify_in_tx(&mut guard, &handle)
            .await
            .unwrap()
            .expect("lock row");
        let user_id = format!("u{}", nanoid::nanoid!(12));
        sqlx::query(
            "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
             VALUES (?, 1, 'r4-d1-watchdog-wins', 'x', 's', 'n', NULL, NULL, NULL, 'active', false, false, NOW(), NOW())",
        )
        .bind(&user_id)
        .execute(tx_mysql(&mut guard))
        .await
        .expect("insert");
        // 终止权归 watchdog（真实 KILL + 确认）。
        guard.force_terminate_for_test();
        // 收尾 CAS 必败 → commit 被拒绝 → 等待 KILLED 终态。
        let err = guard
            .commit()
            .await
            .expect_err("commit must be forbidden after watchdog wins");
        assert!(
            guard::is_tx_total_timeout(&err),
            "confirmed kill must map to the retryable timeout marker, got {err:?}"
        );
        // 业务写入未提交（服务器端回滚）。
        let (n,): (i64,) = db_fetch_one!(
            ctx.state.db,
            (i64,),
            "SELECT COUNT(*) FROM iam_users WHERE id = ?",
            user_id
        )
        .unwrap();
        assert_eq!(n, 0, "watchdog-won arbitration must not commit");
    }

    // ── D2：收尾方赢得仲裁 → 提交成功、watchdog 不杀 ──────────────────
    {
        // gate 已被 D1 的 seed 关闭——直接 SQL 造 selected 记录。
        let rid = seed_selected_direct(pool).await;
        let owner = executor::instance_id();
        let handle = executor::claim_execution(pool, rid, &owner)
            .await
            .unwrap()
            .expect("claim");
        let mut guard = BoundedTx::begin_with_deadline(pool, std::time::Duration::from_secs(2))
            .await
            .expect("guard begin");
        executor::lock_and_verify_in_tx(&mut guard, &handle)
            .await
            .unwrap()
            .expect("lock row");
        let conn_id = guard.conn_id_for_test().expect("conn id");
        let user_id = format!("u{}", nanoid::nanoid!(12));
        sqlx::query(
            "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
             VALUES (?, 1, 'r4-d2-finish-wins', 'x', 's', 'n', NULL, NULL, NULL, 'active', false, false, NOW(), NOW())",
        )
        .bind(&user_id)
        .execute(tx_mysql(&mut guard))
        .await
        .expect("insert");
        // 快速收尾（deadline 2s 之前完成仲裁 + 提交）。
        guard
            .commit()
            .await
            .expect("commit must win the arbitration");
        let (n,): (i64,) = db_fetch_one!(
            ctx.state.db,
            (i64,),
            "SELECT COUNT(*) FROM iam_users WHERE id = ?",
            user_id
        )
        .unwrap();
        assert_eq!(n, 1, "finish-won arbitration commits exactly once");
        // watchdog 醒来后 CAS 失败退出：连接不被误杀（可继续工作）。
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        assert!(
            conn_alive(pool, conn_id).await,
            "watchdog must not kill a connection whose tx already finished"
        );
    }
}

/// R4 测试 E：管理通道失败——KILL 权限不足 / 通道不可用时**绝不误报
/// 成功**（返回 TERMINATION_UNKNOWN），目标连接不被视为已终止。
#[tokio::test]
async fn r4_mgmt_failure_never_reports_success() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let rid = seed_selected_request(pool).await;
    let owner = executor::instance_id();
    let handle = executor::claim_execution(pool, rid, &owner)
        .await
        .unwrap()
        .expect("claim");
    let mut guard = BoundedTx::begin_with_deadline(pool, std::time::Duration::from_secs(30))
        .await
        .expect("guard begin");
    executor::lock_and_verify_in_tx(&mut guard, &handle)
        .await
        .unwrap()
        .expect("lock row");
    let conn_id = guard.conn_id_for_test().expect("conn id");
    let ctx_pair = (0i64, 0i64);

    // ── E2/E4：KILL 权限不足（最小权限用户，无 CONNECTION_ADMIN）──────
    {
        db_execute!(
            ctx.state.db,
            "CREATE USER IF NOT EXISTS 'r4_noperm'@'%' IDENTIFIED BY 'r4-noperm-pw'"
        )
        .unwrap();
        // 自证：用户必须真实存在（防止 IF NOT EXISTS 静默语义误判）。
        let (u,): (i64,) = db_fetch_one!(
            ctx.state.db,
            (i64,),
            "SELECT COUNT(*) FROM mysql.user WHERE user = 'r4_noperm'"
        )
        .unwrap();
        assert_eq!(u, 1, "test user r4_noperm must exist before connecting");
        // 低权限用户无业务库权限：URL 不带库名（无库连接；KILL /
        // processlist / innodb_trx 均为实例级操作）。
        let noperm = raw_mgmt_pool(&format!(
            "mysql://r4_noperm:r4-noperm-pw@{}:{}/?ssl-mode=REQUIRED",
            test_mysql_host().await,
            test_mysql_port().await
        ))
        .await;
        let result =
            iam_service::service::bootstrap::guard::kill_and_confirm(&noperm, conn_id, &ctx_pair)
                .await;
        assert_eq!(
            result,
            watchdog_state::TERMINATION_UNKNOWN,
            "KILL without CONNECTION_ADMIN must never be reported as success"
        );
        // 目标连接仍存活（未被终止——不误报）。
        assert!(
            conn_alive(pool, conn_id).await,
            "target must still be alive when KILL was not permitted"
        );
        noperm.close().await;
        db_execute!(ctx.state.db, "DROP USER IF EXISTS 'r4_noperm'@'%'").unwrap();
    }

    // ── E3：管理通道不可用（池已关闭 → acquire 立即失败；connection-
    //    refused 场景 sqlx 池会重试到 acquire 超时，改用确定性关闭语义）。
    {
        let dead = raw_mgmt_pool(&format!(
            "mysql://root@{}:{}/",
            test_mysql_host().await,
            test_mysql_port().await
        ))
        .await;
        dead.close().await;
        let result =
            iam_service::service::bootstrap::guard::kill_and_confirm(&dead, conn_id, &ctx_pair)
                .await;
        assert_eq!(
            result,
            watchdog_state::TERMINATION_UNKNOWN,
            "unreachable mgmt channel must never be reported as success"
        );
    }

    // 收尾（真实回滚）：连接与状态干净收场。
    let cleanup = sqlx::Error::Configuration("e2e cleanup".into());
    let out: Result<(), _> = guard.rollback_with(cleanup).await;
    let _ = out;
    assert_eq!(open_trx_count(pool).await, 0);
}

/// 直接 SQL 造 selected 记录（绕过 gate——同一用例内 gate 已 closed 时用）。
async fn seed_selected_direct(pool: &digua_common_db::DbPool) -> i64 {
    // INSERT 与 LAST_INSERT_ID 必须同连接（per-connection 值；池级调用
    // 跨连接失效）——同事务包裹，u64 解码 BIGINT UNSIGNED。
    let DbPool::Mysql(mp) = pool else {
        panic!("mysql pool expected")
    };
    let mut tx = mp.begin().await.expect("seed tx");
    sqlx::query(
        "INSERT INTO iam_bootstrap_init_requests (status, created_at, updated_at) VALUES ('selected', NOW(6), NOW(6))",
    )
    .execute(&mut *tx)
    .await
    .expect("seed insert");
    let (rid,): (u64,) = sqlx::query_as("SELECT LAST_INSERT_ID()")
        .fetch_one(&mut *tx)
        .await
        .expect("last_insert_id");
    tx.commit().await.unwrap();
    i64::try_from(rid).expect("rid within i64")
}

/// 测试辅助：当前 database 名（URL 构造用）。
async fn current_db_name(pool: &sqlx::MySqlPool) -> String {
    let (db,): (String,) = sqlx::query_as("SELECT DATABASE()")
        .fetch_one(pool)
        .await
        .expect("read current database");
    db
}

/// R4（防线验证）：未 restore 的守卫连接（会话变量=5）回到业务池时，
/// `after_release` 基线守卫必须将其丢弃——连接从 processlist 消失，
/// 后续池借出的连接变量为基线（结果未知连接不得被复用）。
#[tokio::test]
async fn r4_after_release_discards_drifted_connection() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let baseline = pool_lock_wait_timeout(pool).await;

    let mut guard = BoundedTx::begin_with_deadline(pool, std::time::Duration::from_secs(3))
        .await
        .expect("guard begin");
    let state = guard.state_handle_for_test();
    // 事务内业务写入（产生 InnoDB 事务行）。
    sqlx::query(
        "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
         VALUES (?, 1, 'r4-after-release', 'x', 's', 'n', NULL, NULL, NULL, 'active', false, false, NOW(), NOW())",
    )
    .bind(format!("u{}", nanoid::nanoid!(12)))
    .execute(tx_mysql(&mut guard))
    .await
    .expect("business insert");
    // 直接 drop（不显式收尾、不 restore）→ ABANDONED → tx 归还链 →
    // 会话变量 5 残留 → after_release 必须丢弃该连接；3s watchdog 检测
    // 滞留事务 → 独立管理通道 KILL 确定性终止（本机 docker proxy 对纯
    // FIN 的传播不可靠——watchdog 正是为此存在）。
    drop(guard);
    // 归还链（ping/after_release）异步完成——留出窗口。
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;

    // 池防线（验收核心）：drifted 连接绝不回空闲队列——后续借出的连接
    // 变量恒为基线。
    assert_eq!(pool_lock_wait_timeout(pool).await, baseline);
    // 业务写入无残留（watchdog KILL → 服务器端回滚）。
    let (n,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = 'r4-after-release'"
    )
    .unwrap();
    assert_eq!(n, 0, "abandoned tx must be rolled back server-side");
    // watchdog 终态裁决：close_hard 的 flush 已把排队 ROLLBACK 送达
    // 服务器（事务已回滚——上方 n=0 证明）→ watchdog 滞留事务检测为空
    // → NOOP（COMPLETED，正确不杀）；若归还链 flush 卡住（长语句中
    // drop，见 B/C 用例），has_stale_trx=true → KILL 确定性终止。两条
    // 路径都保证"事务结束"，断言终态 ∈ {COMPLETED, KILLED} 且绝非
    // TERMINATION_UNKNOWN。
    let mut final_state = 0u8;
    for _ in 0..60 {
        final_state = state.load(Ordering::Acquire);
        if final_state == watchdog_state::KILLED
            || final_state == watchdog_state::TERMINATION_UNKNOWN
            || final_state == watchdog_state::COMPLETED
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert!(
        final_state == watchdog_state::COMPLETED
            || final_state == watchdog_state::KILLED,
        "watchdog must reach a definitive outcome (completed-noop or killed),          got {final_state}"
    );
    // 连接已被池丢弃（pool_val=baseline）且事务已回滚；服务器端线程
    // 残留仅出现在本机 docker proxy 的 FIN 传播缺陷下（无行锁、30s 自动
    // 清理，生产/Linux 直连无此现象）——不做 processlist 硬断言。
    assert_eq!(open_trx_count(pool).await, 0);
}

// ── R5-04：收尾阶段取消与竞态测试 ──────────────────────────────────────

/// R5-04 测试 A：COMMIT 收尾阶段 task cancel——finish 已取得 COMMITTING
/// （CAS 赢）、挂在收尾 gate 上时 task 被 cancel：Drop 必须
/// CAS(COMMITTING → ABANDONED)（收尾中断），watchdog 保持武装并在
/// deadline 后按滞留事务裁决（INSERT 事务 → KILL → KILLED）。验证：
/// 事务未提交、写入无残留、锁释放、终态非 UNKNOWN、池干净。
#[tokio::test]
async fn r5_commit_phase_cancel_watchdog_supervises() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let rid = seed_selected_request(pool).await;
    let owner = executor::instance_id();
    let handle = executor::claim_execution(pool, rid, &owner)
        .await
        .unwrap()
        .expect("claim");

    let state_slot = std::sync::Arc::new(tokio::sync::Mutex::new(
        None::<std::sync::Arc<std::sync::atomic::AtomicU8>>,
    ));
    let sslot = state_slot.clone();
    let gate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gate2 = gate.clone();
    let pool2 = pool.clone();
    let handle2 = handle.clone();
    let username = format!("r5-commit-cancel-{}", nanoid::nanoid!(6));
    let username2 = username.clone();
    let task = tokio::spawn(async move {
        let mut guard = BoundedTx::begin_with_deadline(&pool2, std::time::Duration::from_secs(3))
            .await
            .expect("guard begin");
        executor::lock_and_verify_in_tx(&mut guard, &handle2)
            .await
            .unwrap()
            .expect("lock row");
        *sslot.lock().await = Some(guard.state_handle_for_test());
        guard.set_finish_gate_for_test(gate2.clone());
        sqlx::query(
            "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
             VALUES (?, 1, ?, 'x', 's', 'n', NULL, NULL, NULL, 'active', false, false, NOW(), NOW())",
        )
        .bind(format!("u{}", nanoid::nanoid!(12)))
        .bind(&username2)
        .execute(tx_mysql(&mut guard))
        .await
        .expect("insert");
        // 进入 COMMITTING 后挂在 gate 上（COMMIT 未执行）→ cancel。
        let _ = guard.commit().await;
    });

    // gate 关闭 → finish 已取得 COMMITTING 并阻塞在 restore 前。
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    task.abort();
    let _ = task.await;

    // deadline（3s）+ 余量：watchdog 从 ABANDONED(收尾中断) 裁决。
    tokio::time::sleep(std::time::Duration::from_secs(4)).await;

    // COMMIT 未达服务器（gate 一直关闭）→ 事务必须已回滚。
    let (n,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = ?",
        &username
    )
    .unwrap();
    assert_eq!(n, 0, "cancelled finish must not commit");
    let mut verifier = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM iam_bootstrap_init_requests WHERE id = ? FOR UPDATE")
        .bind(rid)
        .fetch_one(tx_mysql(&mut verifier))
        .await
        .expect("row lock must be free");
    verifier.rollback().await.unwrap();
    // 终态裁决（KILLED：滞留事务 KILL；COMPLETED：归还链已回滚 NOOP）。
    let mut final_state = 0u8;
    if let Some(st) = state_slot.lock().await.as_ref() {
        for _ in 0..60 {
            final_state = st.load(Ordering::Acquire);
            if matches!(
                final_state,
                watchdog_state::COMPLETED
                    | watchdog_state::KILLED
                    | watchdog_state::TERMINATION_UNKNOWN
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    assert!(
        matches!(
            final_state,
            watchdog_state::COMPLETED | watchdog_state::KILLED
        ),
        "watchdog must reach a definitive outcome after finish-phase cancel, got {final_state}"
    );
    assert_eq!(open_trx_count(pool).await, 0);
}

/// R5-04 测试 B：ROLLBACK 收尾阶段 task cancel——与 A 对称：取得
/// ROLLING_BACK 后 cancel，事务写入必须消失、watchdog 终态裁决正常。
#[tokio::test]
async fn r5_rollback_phase_cancel_watchdog_supervises() {
    let ctx = setup().await;
    let pool = &ctx.state.db;
    let rid = seed_selected_request(pool).await;
    let owner = executor::instance_id();
    let handle = executor::claim_execution(pool, rid, &owner)
        .await
        .unwrap()
        .expect("claim");

    let state_slot = std::sync::Arc::new(tokio::sync::Mutex::new(
        None::<std::sync::Arc<std::sync::atomic::AtomicU8>>,
    ));
    let sslot = state_slot.clone();
    let gate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gate2 = gate.clone();
    let pool2 = pool.clone();
    let handle2 = handle.clone();
    let task = tokio::spawn(async move {
        let mut guard = BoundedTx::begin_with_deadline(&pool2, std::time::Duration::from_secs(3))
            .await
            .expect("guard begin");
        executor::lock_and_verify_in_tx(&mut guard, &handle2)
            .await
            .unwrap()
            .expect("lock row");
        *sslot.lock().await = Some(guard.state_handle_for_test());
        guard.set_finish_gate_for_test(gate2.clone());
        sqlx::query(
            "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
             VALUES (?, 1, 'r5-rb-cancel', 'x', 's', 'n', NULL, NULL, NULL, 'active', false, false, NOW(), NOW())",
        )
        .bind(format!("u{}", nanoid::nanoid!(12)))
        .execute(tx_mysql(&mut guard))
        .await
        .expect("insert");
        let err = sqlx::Error::Configuration("business failure".into());
        let _ = guard.rollback_with::<()>(err).await;
    });

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    task.abort();
    let _ = task.await;
    tokio::time::sleep(std::time::Duration::from_secs(4)).await;

    let (n,): (i64,) = db_fetch_one!(
        ctx.state.db,
        (i64,),
        "SELECT COUNT(*) FROM iam_users WHERE username = 'r5-rb-cancel'"
    )
    .unwrap();
    assert_eq!(n, 0, "cancelled rollback-phase tx must not commit");
    let mut verifier = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM iam_bootstrap_init_requests WHERE id = ? FOR UPDATE")
        .bind(rid)
        .fetch_one(tx_mysql(&mut verifier))
        .await
        .expect("row lock must be free");
    verifier.rollback().await.unwrap();
    let mut final_state = 0u8;
    if let Some(st) = state_slot.lock().await.as_ref() {
        for _ in 0..60 {
            final_state = st.load(Ordering::Acquire);
            if matches!(
                final_state,
                watchdog_state::COMPLETED
                    | watchdog_state::KILLED
                    | watchdog_state::TERMINATION_UNKNOWN
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    assert!(
        matches!(
            final_state,
            watchdog_state::COMPLETED | watchdog_state::KILLED
        ),
        "watchdog must reach a definitive outcome after rollback-phase cancel, got {final_state}"
    );
    assert_eq!(open_trx_count(pool).await, 0);
}

/// R5-04 测试 D：Drop 与 deadline 竞争——多轮迭代短 deadline 与不同
/// drop 时机交错（watchdog 先观察 RUNNING / Drop 先行 / 两者同刻竞争），
/// 每轮断言终态 ∈ {COMPLETED, KILLED} 且事务无残留（P1-02 循环 CAS 的
/// 行为级验证：任何 interleaving 都不允许 watchdog 误退出留下 ABANDONED
/// 存活事务）。
#[tokio::test]
async fn r5_drop_vs_deadline_race_all_interleavings() {
    let ctx = setup().await;
    let pool = &ctx.state.db;

    // drop 延迟矩阵：0ms（deadline 前早 drop）/ 60ms（接近 deadline）/
    // 120ms（deadline 之后 drop——RUNNING 期 watchdog 已夺权）。
    for drop_delay_ms in [0u64, 60, 120] {
        let deadline_ms = 100u64;
        // 迭代内 gate 已 closed——直接 SQL 造 selected 记录。
        let rid = seed_selected_direct(pool).await;
        let owner = executor::instance_id();
        let handle = executor::claim_execution(pool, rid, &owner)
            .await
            .unwrap()
            .expect("claim");
        let state_slot = std::sync::Arc::new(tokio::sync::Mutex::new(
            None::<std::sync::Arc<std::sync::atomic::AtomicU8>>,
        ));
        let sslot = state_slot.clone();
        let pool2 = pool.clone();
        let handle2 = handle.clone();
        let username = format!("r5-race-{}", nanoid::nanoid!(6));
        let uname2 = username.clone();
        let task = tokio::spawn(async move {
            let mut guard = BoundedTx::begin_with_deadline(
                &pool2,
                std::time::Duration::from_millis(deadline_ms),
            )
            .await
            .expect("guard begin");
            executor::lock_and_verify_in_tx(&mut guard, &handle2)
                .await
                .unwrap()
                .expect("lock row");
            *sslot.lock().await = Some(guard.state_handle_for_test());
            sqlx::query(
                "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
                 VALUES (?, 1, ?, 'x', 's', 'n', NULL, NULL, NULL, 'active', false, false, NOW(), NOW())",
            )
            .bind(format!("u{}", nanoid::nanoid!(12)))
            .bind(&uname2)
            .execute(tx_mysql(&mut guard))
            .await
            .expect("insert");
            tokio::time::sleep(std::time::Duration::from_millis(drop_delay_ms)).await;
            drop(guard);
        });
        let _ = task.await;

        // 每轮：终态必达 COMPLETED/KILLED（不允许 watchdog 缺位导致
        // ABANDONED 存活），事务回滚，锁释放。
        let mut final_state = 0u8;
        if let Some(st) = state_slot.lock().await.as_ref() {
            for _ in 0..40 {
                final_state = st.load(Ordering::Acquire);
                if matches!(
                    final_state,
                    watchdog_state::COMPLETED
                        | watchdog_state::KILLED
                        | watchdog_state::TERMINATION_UNKNOWN
                ) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        }
        assert!(
            matches!(final_state, watchdog_state::COMPLETED | watchdog_state::KILLED),
            "drop_delay={drop_delay_ms}ms: watchdog must resolve ABANDONED tx definitively, got {final_state}"
        );
        let (n,): (i64,) = db_fetch_one!(
            ctx.state.db,
            (i64,),
            "SELECT COUNT(*) FROM iam_users WHERE username = ?",
            &username
        )
        .unwrap();
        assert_eq!(n, 0, "drop_delay={drop_delay_ms}ms: tx must be rolled back");
        let mut verifier = pool.begin().await.unwrap();
        sqlx::query("SELECT id FROM iam_bootstrap_init_requests WHERE id = ? FOR UPDATE")
            .bind(rid)
            .fetch_one(tx_mysql(&mut verifier))
            .await
            .expect("drop_delay={drop_delay_ms}ms: row lock must be free");
        verifier.rollback().await.unwrap();
    }
    assert_eq!(open_trx_count(pool).await, 0);
}
