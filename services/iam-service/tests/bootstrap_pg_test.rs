//! Bootstrap **PostgreSQL** 侧业务行为验证（WP-BOOTSTRAP-01 / SIMPLIFY）。
//!
//! 与 audit/token/notification 的 `pg_roundtrip_test.rs` 同一模式：
//! `TEST_PG_URL` 外部容器模式，未设时打印 `[skip]` 直接通过。每个用例建
//! 唯一数据库（`CREATE DATABASE`），避免并行测试互相污染。
//!
//! 覆盖（与 MySQL 套件 `bootstrap_test.rs` 对应）：
//! 1. `ensure_schema` 在 PG 应用 V011/V012（init requests + admin 认领）
//!    且幂等
//! 2. 首次 Bootstrap 全流程成功 + 每步持久化 + 完成后 404
//! 3. S03/S04 无凭据恢复（按持久化 admin_user_id 绑定）
//! 4. 认领缺失 fail-closed
//! 5. Token Service 已完成但 IAM 未保存步骤状态 → Check-first 恢复

#![cfg(feature = "postgres")]

use idevance_common_db::{db_execute, db_fetch_one, DbPool};
use std::time::Duration;

fn test_pg_url() -> Option<String> {
    match std::env::var("TEST_PG_URL") {
        Ok(url) if !url.trim().is_empty() => Some(url),
        _ => {
            eprintln!("[bootstrap_pg] TEST_PG_URL not set — skipped");
            None
        }
    }
}

fn with_db(url: &str, db: &str) -> String {
    let (base, _) = url.rsplit_once('/').expect("TEST_PG_URL must contain /db");
    format!("{base}/{db}")
}

async fn fresh_pg_db() -> Option<DbPool> {
    let url = test_pg_url()?;
    let db_name = format!(
        "test_iam_bs_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let admin = sqlx::PgPool::connect(&url).await.expect("admin connect pg");
    sqlx::query(&format!("CREATE DATABASE \"{db_name}\""))
        .execute(&admin)
        .await
        .expect("create test database");
    admin.close().await;

    let pool = idevance_common_db::init_pool_with(&with_db(&url, &db_name), 20)
        .await
        .expect("connect fresh pg db");
    iam_service::db::ensure_schema(&pool)
        .await
        .expect("ensure iam schema on pg");
    Some(pool)
}

macro_rules! pg_case {
    ($name:literal, $pool:ident, $body:block) => {
        let Some($pool) = fresh_pg_db().await else {
            eprintln!("[bootstrap_pg] {} skipped (no TEST_PG_URL)", $name);
            return;
        };
        let $pool = &$pool;
        $body
    };
}

// ── schema：V011/V012 应用 + 幂等 ────────────────────────────────────────

#[tokio::test]
async fn pg_ensure_schema_applies_bootstrap_migration_idempotent() {
    pg_case!(
        "pg_ensure_schema_applies_bootstrap_migration_idempotent",
        pool,
        {
            // init requests 表存在且为空；重复 ensure_schema 不炸。
            let (n,): (i64,) = db_fetch_one!(
                pool,
                (i64,),
                "SELECT COUNT(*) FROM iam_bootstrap_init_requests"
            )
            .unwrap();
            assert_eq!(n, 0);
            iam_service::db::ensure_schema(pool).await.unwrap();
            let (n,): (i64,) = db_fetch_one!(
                pool,
                (i64,),
                "SELECT COUNT(*) FROM iam_bootstrap_init_requests"
            )
            .unwrap();
            assert_eq!(n, 0);
            // admin_user_id 列存在（V012）。
            let (has_col,): (i64,) = db_fetch_one!(
        pool,
        (i64,),
        "SELECT COUNT(*) FROM information_schema.columns WHERE table_name = 'iam_bootstrap_init_requests' AND column_name = 'admin_user_id'"
    )
    .unwrap();
            assert_eq!(has_col, 1, "V012 admin_user_id column must exist");
        }
    );
}

// ── AppState / stub helpers（与 MySQL 套件同款）──────────────────────────

fn pg_app_state(pool: &DbPool) -> iam_service::state::AppState {
    use std::sync::Arc as StdArc;
    let url = "postgres://test-local".to_string();

    let config = iam_service::config::Config {
        smtp: Default::default(),
        public: Default::default(),
        app: iam_service::config::AppConfig {
            name: "iam-service".into(),
            host: "0.0.0.0".into(),
            port: 8081,
        },
        database: iam_service::config::DatabaseConfig {
            url: url.clone(),
            max_connections: 20,
            min_connections: 2,
        },
        redis: iam_service::config::RedisConfig {
            url: "redis://x".into(),
            ttl_sec: 86400,
            prefix: "test:".into(),
        },
        jwt: iam_service::config::JwtConfig {
            private_key_path: "/dev/null".into(),
            public_key_path: "/dev/null".into(),
            access_token_ttl_minutes: 15,
            refresh_token_ttl_days: 7,
        },
        consul: iam_service::config::ConsulConfig {
            host: "consul".into(),
            port: 8500,
            service_name: "iam-service".into(),
        },
    };
    let cache = idevance_common_cache::MemoryCache::new(10000);
    let outbox_repo = StdArc::new(idevance_common_event::MySqlOutboxRepo::new(pool.clone()));
    let jwks = StdArc::new(
        idevance_common_jwt::JWKSCache::from_pem(include_str!(
            "../../token-service/tests/fixtures/test_token_public.pem"
        ))
        .expect("test public key must parse"),
    );
    let service_jwt = StdArc::new(idevance_common_jwt::ServiceJwtCache::new(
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
    let token_forward = StdArc::new(
        iam_service::service::token_forward::TokenForwardClient::new(
            service_jwt.clone(),
            String::new(),
        ),
    );
    iam_service::state::AppState::new(
        pool.clone(),
        cache,
        config,
        None,
        outbox_repo,
        jwks,
        service_jwt,
        token_forward,
    )
}

async fn pg_stub_token_service(identity_ready: bool) -> wiremock::MockServer {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let now = chrono::Utc::now().timestamp();
    let svc_claims = serde_json::json!({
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
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": service_jwt, "expires_in": 3600,
        })))
        .mount(&server)
        .await;

    let identity_body = if identity_ready {
        serde_json::json!({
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
        serde_json::json!({
            "identities": [
                {"owner": "iam-service", "exists": true, "status": "active"},
                {"owner": "notification-service", "exists": false, "status": null}
            ],
            "grants": []
        })
    };
    Mock::given(method("GET"))
        .and(path("/internal/bootstrap/readiness"))
        .respond_with(ResponseTemplate::new(200).set_body_json(identity_body))
        .mount(&server)
        .await;

    let ensure_body = if identity_ready {
        serde_json::json!({
            "ensured": [
                {"owner": "iam-service", "audience": "token-service", "exists": true, "status": "active", "system_managed": true},
                {"owner": "notification-service", "audience": "iam-service", "exists": true, "status": "active", "system_managed": true}
            ],
            "conflicts": []
        })
    } else {
        serde_json::json!({"ensured": [], "conflicts": []})
    };
    Mock::given(method("POST"))
        .and(path("/internal/bootstrap/ensure-grants"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ensure_body))
        .mount(&server)
        .await;

    server
}

fn pg_point_state_to(
    state: &iam_service::state::AppState,
    uri: &str,
) -> iam_service::state::AppState {
    use std::sync::Arc as StdArc;
    let mut s = state.clone();
    let service_jwt = StdArc::new(idevance_common_jwt::ServiceJwtCache::new(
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
    let token_forward = StdArc::new(
        iam_service::service::token_forward::TokenForwardClient::new(
            service_jwt.clone(),
            uri.to_string(),
        ),
    );
    s.service_jwt = service_jwt;
    s.token_forward = token_forward;
    s
}

fn pg_admin_req(username: &str) -> iam_service::dto::BootstrapRequest {
    iam_service::dto::BootstrapRequest {
        username: Some(username.into()),
        password: Some("First-Admin-Passw0rd!".into()),
        email: Some("admin@example.com".into()),
        nickname: Some("Bootstrap Admin".into()),
    }
}

fn pg_empty_req() -> iam_service::dto::BootstrapRequest {
    iam_service::dto::BootstrapRequest {
        username: None,
        password: None,
        email: None,
        nickname: None,
    }
}

async fn pg_full_bootstrap(app: &iam_service::state::AppState, stub_uri: &str, username: &str) {
    let state = pg_point_state_to(app, stub_uri);
    iam_service::service::bootstrap::BootstrapService::with_init_password(
        state,
        Some("init-pw-123"),
    )
    .with_token_service_url(stub_uri.to_string())
    .bootstrap(pg_admin_req(username), Some("init-pw-123".into()))
    .await
    .expect("pg full bootstrap must succeed");
}

async fn pg_request_id(pool: &DbPool) -> i64 {
    let (id,): (i64,) = db_fetch_one!(
        pool,
        (i64,),
        "SELECT id FROM iam_bootstrap_init_requests ORDER BY id DESC LIMIT 1"
    )
    .unwrap();
    id
}

async fn pg_rewind_steps(pool: &DbPool, rid: i64, keys: &[&str]) {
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
            step["status"] = serde_json::json!("pending");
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

// ── 用例 ─────────────────────────────────────────────────────────────────

/// 首次 Bootstrap 全流程成功（PG）：7 步全部 completed、业务对象齐备、
/// 认领列持久化、完成后 404。
#[tokio::test]
async fn pg_full_bootstrap_success_then_closed() {
    pg_case!("pg_full_bootstrap_success_then_closed", pool, {
        let app = pg_app_state(pool);
        let stub = pg_stub_token_service(true).await;
        pg_full_bootstrap(&app, &stub.uri(), "admin").await;
        let rid = pg_request_id(pool).await;

        let (steps,): (Option<serde_json::Value>,) = db_fetch_one!(
            pool,
            (Option<serde_json::Value>,),
            "SELECT steps FROM iam_bootstrap_init_requests WHERE id = ?",
            rid
        )
        .unwrap();
        let steps = steps.unwrap();
        for step in steps["steps"].as_array().unwrap() {
            assert_eq!(
                step["status"], "completed",
                "step {} must be completed",
                step["key"]
            );
        }
        let (admin_id,): (Option<String>,) = db_fetch_one!(
            pool,
            (Option<String>,),
            "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
            rid
        )
        .unwrap();
        assert!(admin_id.is_some());
        let (users,): (i64,) = db_fetch_one!(
            pool,
            (i64,),
            "SELECT COUNT(*) FROM iam_users WHERE username = 'admin'"
        )
        .unwrap();
        assert_eq!(users, 1);
        let (bindings,): (i64,) =
            db_fetch_one!(pool, (i64,), "SELECT COUNT(*) FROM iam_user_roles").unwrap();
        assert_eq!(bindings, 2);

        let state = pg_point_state_to(&app, &stub.uri());
        let err = iam_service::service::bootstrap::BootstrapService::with_init_password(
            state,
            Some("init-pw-123"),
        )
        .with_token_service_url(stub.uri().to_string())
        .bootstrap(pg_admin_req("admin"), Some("init-pw-123".into()))
        .await
        .expect_err("bootstrap must be closed after completion");
        assert!(matches!(
            err,
            iam_service::error::IamError::BootstrapCompleted
        ));
    });
}

/// S02 completed、S03/S04 pending → 无凭据恢复成功（PG 与 MySQL 行为
/// 一致），绑定到持久化的 admin_user_id，不重复创建。
#[tokio::test]
async fn pg_s03_s04_pending_recovers_without_credentials() {
    pg_case!("pg_s03_s04_pending_recovers_without_credentials", pool, {
        let app = pg_app_state(pool);
        let stub = pg_stub_token_service(true).await;
        pg_full_bootstrap(&app, &stub.uri(), "admin").await;
        let rid = pg_request_id(pool).await;
        let (admin_id,): (Option<String>,) = db_fetch_one!(
            pool,
            (Option<String>,),
            "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
            rid
        )
        .unwrap();
        let admin_id = admin_id.expect("admin claimed");

        pg_rewind_steps(pool, rid, &["admin_platform_role", "admin_tenant_role"]).await;
        // 使执行可恢复（总状态回 failed）。
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET status = 'failed' WHERE id = ?",
            rid
        )
        .unwrap();

        let state = pg_point_state_to(&app, &stub.uri());
        let resp = iam_service::service::bootstrap::BootstrapService::with_init_password(
            state,
            Some("init-pw-123"),
        )
        .with_token_service_url(stub.uri().to_string())
        .bootstrap(pg_empty_req(), Some("init-pw-123".into()))
        .await
        .expect("PG recovery after S02 must not require credentials");
        assert_eq!(resp.status, "completed");
        assert_eq!(resp.admin_username.as_deref(), Some("admin"));

        let (bindings,): (i64,) = db_fetch_one!(
            pool,
            (i64,),
            "SELECT COUNT(*) FROM iam_user_roles WHERE user_id = ?",
            &admin_id
        )
        .unwrap();
        assert_eq!(
            bindings, 2,
            "platform_admin + tenant_admin both bound to claimed admin"
        );
    });
}

/// admin_user_id 认领缺失（异常数据）→ S03/S04 fail-closed。
#[tokio::test]
async fn pg_missing_claim_fails_closed() {
    pg_case!("pg_missing_claim_fails_closed", pool, {
        let app = pg_app_state(pool);
        let stub = pg_stub_token_service(true).await;
        pg_full_bootstrap(&app, &stub.uri(), "admin").await;
        let rid = pg_request_id(pool).await;

        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET admin_user_id = NULL WHERE id = ?",
            rid
        )
        .unwrap();
        pg_rewind_steps(pool, rid, &["admin_platform_role"]).await;
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET status = 'failed' WHERE id = ?",
            rid
        )
        .unwrap();

        let state = pg_point_state_to(&app, &stub.uri());
        let err = iam_service::service::bootstrap::BootstrapService::with_init_password(
            state,
            Some("init-pw-123"),
        )
        .with_token_service_url(stub.uri().to_string())
        .bootstrap(pg_empty_req(), Some("init-pw-123".into()))
        .await
        .expect_err("missing claim must fail closed");
        assert!(matches!(
            err,
            iam_service::error::IamError::BootstrapConflict(_)
        ));
    });
}

/// 跨服务不确定结果：token-service 已完成但 IAM 未保存步骤状态 →
/// 恢复走 Check-first 确认（PG），不重复创建。
#[tokio::test]
async fn pg_recovery_confirms_remote_steps_via_check() {
    pg_case!("pg_recovery_confirms_remote_steps_via_check", pool, {
        let app = pg_app_state(pool);
        let stub = pg_stub_token_service(true).await;
        pg_full_bootstrap(&app, &stub.uri(), "admin").await;
        let rid = pg_request_id(pool).await;

        pg_rewind_steps(
            pool,
            rid,
            &[
                "internal_identities",
                "grant_iam_to_token",
                "grant_ntf_to_iam",
            ],
        )
        .await;
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET status = 'failed' WHERE id = ?",
            rid
        )
        .unwrap();

        let state = pg_point_state_to(&app, &stub.uri());
        let resp = iam_service::service::bootstrap::BootstrapService::with_init_password(
            state,
            Some("init-pw-123"),
        )
        .with_token_service_url(stub.uri().to_string())
        .bootstrap(pg_empty_req(), Some("init-pw-123".into()))
        .await
        .expect("recovery must confirm remote steps and complete");
        assert_eq!(resp.status, "completed");
    });
}

/// P2-02（PG）：failed 状态持久化失败必须显式暴露（不能静默吞掉）。
#[tokio::test]
async fn pg_failed_state_persist_failure_is_surfaced_as_internal() {
    pg_case!(
        "pg_failed_state_persist_failure_is_surfaced_as_internal",
        pool,
        {
            use iam_service::service::bootstrap::{executor, persist_step_failure};

            let rid = executor::create_request(pool)
                .await
                .expect("create request");

            // 注入：init requests 表改名 → mark_step_failed 的 UPDATE 必失败。
            db_execute!(
                pool,
                "ALTER TABLE iam_bootstrap_init_requests RENAME TO iam_bootstrap_init_requests_inject"
            )
            .expect("rename table (inject persist failure)");
            let err = persist_step_failure(
                pool,
                rid,
                "default_tenant",
                &serde_json::json!({}),
                "step_conflict",
                iam_service::error::IamError::BootstrapStepFailed(
                    "step default_tenant failed".into(),
                ),
            )
            .await;
            db_execute!(
                pool,
                "ALTER TABLE iam_bootstrap_init_requests_inject RENAME TO iam_bootstrap_init_requests"
            )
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
                pool,
                rid,
                "default_tenant",
                &serde_json::json!({"steps": "injected"}),
                "step_conflict",
                iam_service::error::IamError::BootstrapStepFailed(
                    "step default_tenant failed".into(),
                ),
            )
            .await;
            assert!(
                matches!(err, iam_service::error::IamError::BootstrapStepFailed(_)),
                "business error must pass through when persist succeeds, got {err:?}"
            );
            let (status,): (String,) = db_fetch_one!(
                pool,
                (String,),
                "SELECT status FROM iam_bootstrap_init_requests WHERE id = ?",
                rid
            )
            .expect("fetch status");
            assert_eq!(status, "failed");

            // 0 行路径：目标记录不存在 → Internal（不假定持久化成功）。
            let err = persist_step_failure(
                pool,
                999_999,
                "default_tenant",
                &serde_json::json!({}),
                "x",
                iam_service::error::IamError::BootstrapStepFailed(
                    "step default_tenant failed".into(),
                ),
            )
            .await;
            match err {
                iam_service::error::IamError::Internal(msg) => {
                    assert!(msg.contains("affected 0 rows"), "msg: {msg}");
                }
                other => panic!("expected Internal for 0-row update, got {other:?}"),
            }
        }
    );
}

/// P2-02（PG）：persist_step_progress / mark_completed 更新 0 行绝不视为
/// 成功（记录不存在 / 状态前置不满足都回查原因）；正常路径不受影响。
#[tokio::test]
async fn pg_persist_rowcount_anomalies_are_surfaced_as_internal() {
    pg_case!(
        "pg_persist_rowcount_anomalies_are_surfaced_as_internal",
        pool,
        {
            use iam_service::service::bootstrap::{
                executor, finalize_completion, persist_step_state,
            };

            let rid = executor::create_request(pool)
                .await
                .expect("create request");

            // 正常路径：running 记录 persist 恰 1 行。
            persist_step_state(
                pool,
                rid,
                &serde_json::json!({"steps": "v1"}),
                chrono::Utc::now(),
            )
            .await
            .expect("persist on running record");

            // mark_completed 正常路径：恰 1 行，总状态落 completed。
            finalize_completion(
                pool,
                rid,
                &serde_json::json!({"steps": "v1"}),
                chrono::Utc::now(),
            )
            .await
            .expect("finalize on running record");
            let (status,): (String,) = db_fetch_one!(
                pool,
                (String,),
                "SELECT status FROM iam_bootstrap_init_requests WHERE id = ?",
                rid
            )
            .expect("fetch status");
            assert_eq!(status, "completed");

            // persist_step_progress 0 行——记录不存在：Internal + 原因回查。
            let err = persist_step_state(pool, 999_999, &serde_json::json!({}), chrono::Utc::now())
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
            let err = persist_step_state(pool, rid, &serde_json::json!({}), chrono::Utc::now())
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
            let err =
                finalize_completion(pool, 999_999, &serde_json::json!({}), chrono::Utc::now())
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
    );
}
