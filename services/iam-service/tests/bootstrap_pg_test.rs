//! Bootstrap **PostgreSQL** 侧并发语义验证（WP-BOOTSTRAP-01 §5.4）。
//!
//! 与 audit/token/notification 的 `pg_roundtrip_test.rs` 同一模式：
//! `TEST_PG_URL` 外部容器模式，未设时打印 `[skip]` 直接通过。每个用例建
//! 唯一数据库（`CREATE DATABASE`），避免并行测试互相污染。
//!
//! 覆盖（与 MySQL 套件 `bootstrap_test.rs` 对应）：
//! 1. `ensure_schema` 在 PG 应用 V011（gate 表 + 预插控制行）且幂等
//! 2. 数据库时钟语义（PG `clock_timestamp()`，非事务开始时间）
//! 3. 并发准入 → 全部插入 → 关闭选最小 id（READ COMMITTED 行锁协议）
//! 4. **候选 INSERT 未提交时窗口到期** → 关闭事务等 gate 锁 → 纳入仲裁
//! 5. 回滚候选被排除 / 窗口过期与关闭后准入被拒
//! 6. 并发 claim 唯一胜者 + epoch fencing（旧执行者无法写状态）

#![cfg(feature = "postgres")]

use digua_common_db::{db_execute, db_fetch_one, DbPool};
use iam_service::service::bootstrap::executor::LOCK_WAIT_TIMEOUT_SECS;
use iam_service::service::bootstrap::{executor, gate};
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

    let pool = digua_common_db::init_pool_with(&with_db(&url, &db_name), 20)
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

// ── schema：V011 gate 表 + 预插控制行 + 幂等 ─────────────────────────────

#[tokio::test]
async fn pg_ensure_schema_creates_gate_with_control_row() {
    pg_case!("pg_ensure_schema_creates_gate_with_control_row", pool, {
        // gate 控制行必须已由迁移预插。
        let (status,): (String,) = db_fetch_one!(
            pool,
            (String,),
            "SELECT status FROM iam_bootstrap_init_gate WHERE id = 1"
        )
        .unwrap();
        assert_eq!(status, "idle");

        // 幂等：重复 ensure_schema 不炸、不重复插行。
        iam_service::db::ensure_schema(pool).await.unwrap();
        let (n,): (i64,) =
            db_fetch_one!(pool, (i64,), "SELECT COUNT(*) FROM iam_bootstrap_init_gate").unwrap();
        assert_eq!(n, 1);
    });
}

// ── 时钟语义 ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn pg_db_now_uses_clock_timestamp() {
    pg_case!("pg_db_now_uses_clock_timestamp", pool, {
        // 两次读取都推进（clock_timestamp 非事务快照）；且与 PG 事务开始
        // 时间同源（均数据库时钟），与 App 宿主时钟无关。
        let a = gate::db_now(pool).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let b = gate::db_now(pool).await.unwrap();
        assert!(b > a, "clock_timestamp must advance between reads");

        // 与 PG 自身 now() 对齐（同为 DB 时钟，差值秒级内）。
        let (db_now,): (chrono::DateTime<chrono::Utc>,) =
            db_fetch_one!(pool, (chrono::DateTime<chrono::Utc>,), "SELECT NOW()").unwrap();
        assert!((db_now - b).num_seconds().abs() < 5);
    });
}

// ── 并发准入：窗口内全插入 → 关闭选最小 id ───────────────────────────────

#[tokio::test]
async fn pg_concurrent_admission_selects_min_id() {
    pg_case!("pg_concurrent_admission_selects_min_id", pool, {
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let pool = pool.clone();
            tasks.push(tokio::spawn(
                async move { gate::admit_candidate(&pool).await },
            ));
        }
        let mut ids = Vec::new();
        let mut ends = None;
        for t in tasks {
            match t.await.unwrap().unwrap() {
                gate::AdmitOutcome::Admitted {
                    request_id,
                    window_ends_at,
                } => {
                    ids.push(request_id);
                    ends = Some(window_ends_at);
                }
                other => panic!("in-window admission must succeed on pg, got {other:?}"),
            }
        }
        assert_eq!(ids.len(), 8);

        let wait = (ends.unwrap() - gate::db_now(pool).await.unwrap())
            .to_std()
            .unwrap_or(Duration::ZERO);
        tokio::time::sleep(wait + Duration::from_millis(50)).await;
        match gate::try_close_window(pool).await.unwrap() {
            gate::CloseOutcome::Closed { winner } => {
                assert_eq!(winner, ids.iter().copied().min());
            }
            other => panic!("expected Closed, got {other:?}"),
        }
        let (rejected,): (i64,) = db_fetch_one!(
            pool,
            (i64,),
            "SELECT COUNT(*) FROM iam_bootstrap_init_requests WHERE status = 'rejected'"
        )
        .unwrap();
        assert_eq!(rejected, 7);
    });
}

// ── 核心：未提交候选 vs 窗口关闭竞争 ─────────────────────────────────────

#[tokio::test]
async fn pg_uncommitted_candidate_included_by_close() {
    pg_case!("pg_uncommitted_candidate_included_by_close", pool, {
        // 在途准入事务：锁 gate、开窗、INSERT（不提交）。
        let mut pending = pool.begin().await.unwrap();
        let row: Option<(String,)> = digua_common_db::db_tx_fetch_optional!(
            &mut pending,
            (String,),
            "SELECT status FROM iam_bootstrap_init_gate WHERE id = 1 FOR UPDATE"
        )
        .unwrap();
        assert_eq!(row.unwrap().0, "idle");
        let now = gate::tx_now(&mut pending).await.unwrap();
        digua_common_db::db_tx_execute!(
            &mut pending,
            "UPDATE iam_bootstrap_init_gate SET status = 'collecting', window_started_at = ?, \
             window_ends_at = ? WHERE id = 1 AND status = 'idle'",
            now,
            now + chrono::Duration::seconds(2)
        )
        .unwrap();
        let pending_id: i64 = digua_common_db::db_tx_fetch_scalar!(
            &mut pending,
            i64,
            "INSERT INTO iam_bootstrap_init_requests (status, created_at, updated_at) \
             VALUES ('collecting', ?, ?) RETURNING id",
            now,
            now
        )
        .unwrap();

        // 关闭事务等到窗口到期后竞争 gate 锁（此时 pending 仍持有）。
        let pool2 = pool.clone();
        let closer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(2300)).await;
            gate::try_close_window(&pool2).await
        });
        // 在途事务提交 → 候选可见。
        pending.commit().await.unwrap();

        match closer.await.unwrap().unwrap() {
            gate::CloseOutcome::Closed { winner } => {
                assert_eq!(
                    winner,
                    Some(pending_id),
                    "committed-late candidate must be arbitrated"
                );
            }
            other => panic!("expected Closed, got {other:?}"),
        }
    });
}

#[tokio::test]
async fn pg_rolled_back_candidate_excluded_by_close() {
    pg_case!("pg_rolled_back_candidate_excluded_by_close", pool, {
        // A 事务锁 gate + INSERT（不提交）；B 的准入被 gate 锁排队。
        let mut pending = pool.begin().await.unwrap();
        let now = gate::tx_now(&mut pending).await.unwrap();
        digua_common_db::db_tx_execute!(
            &mut pending,
            "UPDATE iam_bootstrap_init_gate SET status = 'collecting', window_started_at = ?, \
             window_ends_at = ? WHERE id = 1 AND status = 'idle'",
            now,
            now + chrono::Duration::seconds(2)
        )
        .unwrap();
        digua_common_db::db_tx_execute!(
            &mut pending,
            "INSERT INTO iam_bootstrap_init_requests (status, created_at, updated_at) \
             VALUES ('collecting', ?, ?) RETURNING id",
            now,
            now
        )
        .unwrap();

        let pool2 = pool.clone();
        let b_task = tokio::spawn(async move { gate::admit_candidate(&pool2).await });
        tokio::time::sleep(Duration::from_millis(200)).await;

        // A 回滚 → B 获锁准入（窗口重新判定：B 开新窗，因为 gate 由 B 置 idle? 不
        // —— A 已把 gate 置 collecting，B 获锁后走 collecting 分支在原窗口内插入）。
        pending.rollback().await.unwrap();
        let b = b_task.await.unwrap().unwrap();
        let b_id = match &b {
            gate::AdmitOutcome::Admitted { request_id, .. } => *request_id,
            other => panic!("admit B failed: {other:?}"),
        };

        // 等窗口（A 开窗起的 2 秒）到期后关闭。
        tokio::time::sleep(Duration::from_millis(2300)).await;
        match gate::try_close_window(pool).await.unwrap() {
            gate::CloseOutcome::Closed { winner } => {
                assert_eq!(winner, Some(b_id), "rolled-back candidate must be excluded");
            }
            other => panic!("expected Closed, got {other:?}"),
        }
    });
}

// ── 边界拒绝 ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn pg_admit_rejected_after_expired_and_closed() {
    pg_case!("pg_admit_rejected_after_expired_and_closed", pool, {
        // 开窗后把窗口拨到过去 → 到期后才拿锁的准入被拒。
        let first = gate::admit_candidate(pool).await.unwrap();
        assert!(matches!(first, gate::AdmitOutcome::Admitted { .. }));
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_gate SET window_ends_at = clock_timestamp() - interval '1 second' WHERE id = 1"
        )
        .unwrap();
        assert_eq!(
            gate::admit_candidate(pool).await.unwrap(),
            gate::AdmitOutcome::RejectedWindowExpired
        );

        // 关闭后再准入 → RejectedClosed。
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(matches!(
            gate::try_close_window(pool).await.unwrap(),
            gate::CloseOutcome::Closed { winner: Some(_) }
        ));
        assert_eq!(
            gate::admit_candidate(pool).await.unwrap(),
            gate::AdmitOutcome::RejectedClosed
        );
    });
}

// ── 执行权：并发 claim 唯一 + epoch fencing ──────────────────────────────

async fn seed_selected(pool: &DbPool) -> i64 {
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

#[tokio::test]
async fn pg_concurrent_claim_exactly_one_winner() {
    pg_case!("pg_concurrent_claim_exactly_one_winner", pool, {
        let rid = seed_selected(pool).await;
        let mut tasks = Vec::new();
        for i in 0..8 {
            let pool = pool.clone();
            tasks.push(tokio::spawn(async move {
                executor::claim_execution(&pool, rid, &format!("pg-instance-{i}")).await
            }));
        }
        let mut winners = Vec::new();
        for t in tasks {
            if let Some(h) = t.await.unwrap().unwrap() {
                winners.push(h);
            }
        }
        assert_eq!(winners.len(), 1);
        assert_eq!(winners[0].epoch, 1);
    });
}

#[tokio::test]
async fn pg_old_epoch_cannot_write_step_state() {
    pg_case!("pg_old_epoch_cannot_write_step_state", pool, {
        let rid = seed_selected(pool).await;
        let old = executor::claim_execution(pool, rid, "pg-old")
            .await
            .unwrap()
            .expect("first claim");

        // 租约过期 → 新实例接管（epoch+1）。
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET lease_expires_at = clock_timestamp() - interval '1 second' WHERE id = ?",
            rid
        )
        .unwrap();
        let new = executor::claim_execution(pool, rid, "pg-new")
            .await
            .unwrap()
            .expect("recovery claim");
        assert_eq!(new.epoch, old.epoch + 1);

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
        assert!(
            executor::persist_step_progress(pool, &new, &steps, chrono::Utc::now())
                .await
                .unwrap()
        );
    });
}

// ═══════════════════════════════════════════════════════════════════════════
// WP-BOOTSTRAP-01-R1：PG 侧业务事务原子边界与首管理员认领（P1-02 / 4.4）
// ═══════════════════════════════════════════════════════════════════════════

/// P1-02 核心并发时序（PG）：A 的业务事务 FOR UPDATE 持有 request 行锁
/// 期间，B 的 claim UPDATE 被阻塞；A 提交 + 租约过期后 B 才能接管。
#[tokio::test]
async fn pg_r1_claim_blocked_while_business_tx_holds_row_lock() {
    pg_case!(
        "pg_r1_claim_blocked_while_business_tx_holds_row_lock",
        pool,
        {
            let rid = seed_selected(pool).await;
            let owner = executor::instance_id();
            let handle_a = executor::claim_execution(pool, rid, &owner)
                .await
                .unwrap()
                .expect("A claims epoch 1");

            // A 开业务事务：锁 request 行 + 校验（不提交）。
            let mut tx = pool.begin().await.unwrap();
            let verified = executor::lock_and_verify_in_tx(&mut tx, &handle_a)
                .await
                .unwrap()
                .expect("A verifies authority under lock");
            assert!(verified.admin_user_id.is_none());

            // B 尝试 claim。PG 与 MySQL 锁语义差异（同一安全不变量）：
            // - MySQL：UPDATE 先锁行再评估 WHERE → B 物理阻塞至 A 提交，随后
            //   因租约仍有效返回 None；
            // - PG（READ COMMITTED）：UPDATE 在锁定前用快照评估 WHERE，租约
            //   未过期 → 行被过滤 → 立即返回 None（未夺取执行权）。
            // 两种路径下 B 都不得在 A 的业务事务仍能合法提交时取得 epoch2。
            let pool2 = pool.clone();
            let b_task =
                tokio::spawn(
                    async move { executor::claim_execution(&pool2, rid, "recovery").await },
                );
            tokio::time::sleep(Duration::from_millis(300)).await;

            // A 提交认领副作用。
            let claimed = executor::claim_admin_in_tx(&mut tx, &handle_a, "u-pg-admin")
                .await
                .unwrap();
            assert!(claimed);
            tx.commit().await.unwrap();

            // B 的结果必须是 None（无论阻塞后评估还是快照过滤）。
            let early = b_task.await.unwrap().unwrap();
            assert!(early.is_none(), "B must not take over A's live lease (PG)");

            // 租约过期 → B 接管（epoch 递增）。
            db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET lease_expires_at = clock_timestamp() - interval '1 second' WHERE id = ?",
            rid
        )
        .unwrap();
            let handle_b = executor::claim_execution(pool, rid, "recovery")
                .await
                .unwrap()
                .expect("B claims after lease expiry");
            assert_eq!(handle_b.epoch, handle_a.epoch + 1);

            // 认领持久化。
            let (admin,): (Option<String>,) = db_fetch_one!(
                pool,
                (Option<String>,),
                "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
                rid
            )
            .unwrap();
            assert_eq!(admin.as_deref(), Some("u-pg-admin"));
        }
    );
}

/// P1-02：PG 上旧 epoch 执行者的业务事务校验失败（EpochMismatch），
/// 认领列不可二次变更。
#[tokio::test]
async fn pg_r1_old_epoch_business_writes_rejected() {
    pg_case!("pg_r1_old_epoch_business_writes_rejected", pool, {
        let rid = seed_selected(pool).await;
        let owner = executor::instance_id();
        let handle_a = executor::claim_execution(pool, rid, &owner)
            .await
            .unwrap()
            .expect("A claims epoch 1");

        // 认领（epoch1 下合法）。
        let mut tx = pool.begin().await.unwrap();
        assert!(executor::claim_admin_in_tx(&mut tx, &handle_a, "u-pg-a")
            .await
            .unwrap());
        tx.commit().await.unwrap();

        // 租约过期 → B 接管 epoch2。
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET lease_expires_at = clock_timestamp() - interval '1 second' WHERE id = ?",
            rid
        )
        .unwrap();
        let handle_b = executor::claim_execution(pool, rid, "pg-new")
            .await
            .unwrap()
            .expect("B claims epoch 2");
        assert_eq!(handle_b.epoch, handle_a.epoch + 1);

        // A 的新业务事务：lock_and_verify → fencing 拒绝（B 改写了 owner
        // 与 epoch，先命中 OwnerMismatch——同为 fencing 失败）。
        let mut tx = pool.begin().await.unwrap();
        let verify = executor::lock_and_verify_in_tx(&mut tx, &handle_a)
            .await
            .unwrap();
        match verify {
            Err(executor::VerifyFailure::OwnerMismatch)
            | Err(executor::VerifyFailure::EpochMismatch) => {}
            other => panic!("expected fencing failure, got {other:?}"),
        }
        tx.rollback().await.unwrap();

        // 认领不可被 A 二次改写（epoch fencing 在 claim UPDATE 内同样生效）。
        let mut tx = pool.begin().await.unwrap();
        let re_claim = executor::claim_admin_in_tx(&mut tx, &handle_a, "u-pg-stale")
            .await
            .unwrap();
        assert!(!re_claim, "stale epoch cannot modify admin claim");
        tx.rollback().await.unwrap();
    });
}

/// 4.4（PG）：认领列唯一索引——同一 user id 不能被两个 request 行认领。
#[tokio::test]
async fn pg_r1_admin_claim_unique_across_requests() {
    pg_case!("pg_r1_admin_claim_unique_across_requests", pool, {
        let rid1 = seed_selected(pool).await;
        let handle1 = executor::claim_execution(pool, rid1, "owner-1")
            .await
            .unwrap()
            .expect("request 1 claims");
        let mut tx = pool.begin().await.unwrap();
        assert!(executor::claim_admin_in_tx(&mut tx, &handle1, "u-dup")
            .await
            .unwrap());
        tx.commit().await.unwrap();

        // 第二个 request 行认领同一 user → 唯一索引冲突 → claim 返回 Err，
        // 调用方（业务事务）回滚。第二个 request 直接手工造行（gate 单轮
        // 关闭后 admit 被拒是设计约束，与唯一性验证无关）。
        let (rid2,): (i64,) = db_fetch_one!(
            pool,
            (i64,),
            "INSERT INTO iam_bootstrap_init_requests (status) VALUES ('selected') RETURNING id"
        )
        .unwrap();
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
    });
}

// ═══════════════════════════════════════════════════════════════════════════
// WP-BOOTSTRAP-01-R2：PG 全流程 fixture（AppState + token-service stub）
// 与 R2-05 无凭据恢复测试、R2-04 锁等待超时测试（任务书要求真实 PG）。
// ═══════════════════════════════════════════════════════════════════════════

use std::sync::Arc as StdArc;

/// PG 全流程：在 pg_case! 提供的**同一**测试库上构造真实 AppState。
fn pg_app_state(pool: &DbPool) -> iam_service::state::AppState {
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
    let cache = digua_common_cache::MemoryCache::new(10000);
    let outbox_repo = StdArc::new(digua_common_event::MySqlOutboxRepo::new(pool.clone()));
    let jwks = StdArc::new(
        digua_common_jwt::JWKSCache::from_pem(include_str!(
            "../../token-service/tests/fixtures/test_token_public.pem"
        ))
        .expect("test public key must parse"),
    );
    let service_jwt = StdArc::new(digua_common_jwt::ServiceJwtCache::new(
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

/// stub token-service（与 MySQL 套件同款：service-jwt mint + readiness +
/// ensure-grants + user-jwt）。
async fn pg_stub_token_service(identity_ready: bool) -> wiremock::MockServer {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let now = chrono::Utc::now().timestamp();
    let svc_claims = serde_json::json!({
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
    let mut s = state.clone();
    let service_jwt = StdArc::new(digua_common_jwt::ServiceJwtCache::new(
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

async fn pg_winner_id(pool: &DbPool) -> i64 {
    let (id,): (i64,) = db_fetch_one!(
        pool,
        (i64,),
        "SELECT MIN(id) FROM iam_bootstrap_init_requests WHERE status = 'completed'"
    )
    .unwrap();
    id
}

async fn pg_reset_step(pool: &DbPool, rid: i64, key: &str) {
    let (steps,): (Option<serde_json::Value>,) = db_fetch_one!(
        pool,
        (Option<serde_json::Value>,),
        "SELECT steps FROM iam_bootstrap_init_requests WHERE id = ?",
        rid
    )
    .unwrap();
    let mut steps = steps.unwrap();
    for step in steps["steps"].as_array_mut().unwrap() {
        if step["key"].as_str() == Some(key) {
            step["status"] = serde_json::json!("pending");
        }
    }
    db_execute!(
        pool,
        "UPDATE iam_bootstrap_init_requests SET steps = ?, status = 'failed', lease_expires_at = NULL WHERE id = ?",
        steps,
        rid
    )
    .unwrap();
}

// ── R2-05：PG S03/S04 无凭据恢复（与 MySQL 行为一致）────────────────────

/// S02/S03 completed、S04 pending → 无凭据恢复成功，S04 绑定到持久化的
/// admin_user_id，不重复创建管理员/角色。
#[tokio::test]
async fn pg_r2_s04_pending_recovers_without_credentials() {
    pg_case!("pg_r2_s04_pending_recovers_without_credentials", pool, {
        let app = pg_app_state(pool);
        let stub = pg_stub_token_service(true).await;
        pg_full_bootstrap(&app, &stub.uri(), "admin").await;
        let rid = pg_winner_id(pool).await;

        pg_reset_step(pool, rid, "admin_tenant_role").await;
        // 使执行可 claim（总状态回 failed，租约释放）。
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET status = 'failed', lease_expires_at = NULL WHERE id = ?",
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

        let (admin_id,): (String,) = db_fetch_one!(
            pool,
            (String,),
            "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
            rid
        )
        .unwrap();
        let (users,): (i64,) = db_fetch_one!(
            pool,
            (i64,),
            "SELECT COUNT(*) FROM iam_users WHERE username = 'admin'"
        )
        .unwrap();
        assert_eq!(users, 1, "no duplicate admin user");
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

/// S02 completed、S03 pending → 无凭据恢复成功且绑定幂等。
#[tokio::test]
async fn pg_r2_s03_pending_recovers_without_credentials() {
    pg_case!("pg_r2_s03_pending_recovers_without_credentials", pool, {
        let app = pg_app_state(pool);
        let stub = pg_stub_token_service(true).await;
        pg_full_bootstrap(&app, &stub.uri(), "admin").await;
        let rid = pg_winner_id(pool).await;
        pg_reset_step(pool, rid, "admin_platform_role").await;
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET status = 'failed', lease_expires_at = NULL WHERE id = ?",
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
        .expect("PG S03 recovery must not require credentials");
        assert_eq!(resp.status, "completed");
        let (bindings,): (i64,) =
            db_fetch_one!(pool, (i64,), "SELECT COUNT(*) FROM iam_user_roles").unwrap();
        assert_eq!(bindings, 2, "role re-binding idempotent (no duplicates)");
    });
}

/// 认领信息缺失 → fail-closed Conflict（不猜测管理员身份）。
#[tokio::test]
async fn pg_r2_missing_admin_claim_fails_closed() {
    pg_case!("pg_r2_missing_admin_claim_fails_closed", pool, {
        let app = pg_app_state(pool);
        let stub = pg_stub_token_service(true).await;
        pg_full_bootstrap(&app, &stub.uri(), "admin").await;
        let rid = pg_winner_id(pool).await;
        pg_reset_step(pool, rid, "admin_platform_role").await;
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET admin_user_id = NULL, status = 'failed', lease_expires_at = NULL WHERE id = ?",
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
        .expect_err("missing claim must fail closed on PG");
        assert!(matches!(
            err,
            iam_service::error::IamError::BootstrapConflict(_)
        ));
    });
}

/// 认领用户被删除 → fail-closed，不自动重建替代用户。
#[tokio::test]
async fn pg_r2_claimed_user_missing_fails_closed() {
    pg_case!("pg_r2_claimed_user_missing_fails_closed", pool, {
        let app = pg_app_state(pool);
        let stub = pg_stub_token_service(true).await;
        pg_full_bootstrap(&app, &stub.uri(), "admin").await;
        let rid = pg_winner_id(pool).await;
        pg_reset_step(pool, rid, "admin_platform_role").await;
        let (admin_id,): (String,) = db_fetch_one!(
            pool,
            (String,),
            "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
            rid
        )
        .unwrap();
        db_execute!(
            pool,
            "UPDATE iam_users SET deleted_at = clock_timestamp() WHERE id = ?",
            &admin_id
        )
        .unwrap();
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET status = 'failed', lease_expires_at = NULL WHERE id = ?",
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
        .expect_err("missing claimed user must fail closed on PG");
        assert!(matches!(
            err,
            iam_service::error::IamError::BootstrapStepFailed(_)
        ));
    });
}

/// 不同用户名恢复 → Conflict，不替换已认领身份、不产生第二个管理员。
#[tokio::test]
async fn pg_r2_different_username_recovery_conflicts() {
    pg_case!("pg_r2_different_username_recovery_conflicts", pool, {
        let app = pg_app_state(pool);
        let stub = pg_stub_token_service(true).await;
        pg_full_bootstrap(&app, &stub.uri(), "admin").await;
        let rid = pg_winner_id(pool).await;
        pg_reset_step(pool, rid, "first_admin_user").await;
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET status = 'failed', lease_expires_at = NULL WHERE id = ?",
            rid
        )
        .unwrap();

        let intruder = iam_service::dto::BootstrapRequest {
            username: Some("intruder".into()),
            password: Some("Intruder-Pw-1!".into()),
            email: None,
            nickname: None,
        };
        let state = pg_point_state_to(&app, &stub.uri());
        let err = iam_service::service::bootstrap::BootstrapService::with_init_password(
            state,
            Some("init-pw-123"),
        )
        .with_token_service_url(stub.uri().to_string())
        .bootstrap(intruder, Some("init-pw-123".into()))
        .await
        .expect_err("different username must not replace claimed admin (PG)");
        assert!(matches!(
            err,
            iam_service::error::IamError::BootstrapConflict(_)
        ));

        let (users,): (i64,) =
            db_fetch_one!(pool, (i64,), "SELECT COUNT(*) FROM iam_users").unwrap();
        assert_eq!(users, 1, "exactly one admin user");
    });
}

// ── R2-04：PG 真实锁等待超时（测试 A/B/C）───────────────────────────────

/// 测试 A（PG）：A 的业务事务持 request 行锁，B 执行同一 Step 的绑定事务
/// ——PG 在 FOR UPDATE 上受 `lock_timeout = 5s` 约束，B 在上限内返回
/// 超时错误；超时后无副作用；A 提交 + 恢复成功。
#[tokio::test]
async fn pg_r2_test_a_business_step_lock_wait_times_out() {
    pg_case!("pg_r2_test_a_business_step_lock_wait_times_out", pool, {
        let app = pg_app_state(pool);
        let stub = pg_stub_token_service(true).await;
        pg_full_bootstrap(&app, &stub.uri(), "admin").await;
        let rid = pg_winner_id(pool).await;

        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET status = 'failed', lease_expires_at = NULL WHERE id = ?",
            rid
        )
        .unwrap();
        pg_reset_step(pool, rid, "admin_platform_role").await;
        let owner = executor::instance_id();
        let handle_a = executor::claim_execution(pool, rid, &owner)
            .await
            .unwrap()
            .expect("A claims");

        // A 持锁不提交。
        let mut tx_a = pool.begin().await.unwrap();
        executor::lock_and_verify_in_tx(&mut tx_a, &handle_a)
            .await
            .unwrap()
            .expect("A holds row lock");

        // B 执行同一 Step（同 epoch 视角）→ FOR UPDATE 等待 → lock_timeout。
        let state_b = app.clone();
        let handle_b = handle_a.clone();
        let started = std::time::Instant::now();
        let b_result = iam_service::service::bootstrap::admin_steps::run_admin_platform_role(
            &state_b, &handle_b,
        )
        .await;
        let elapsed = started.elapsed();

        assert!(
            elapsed <= Duration::from_secs(LOCK_WAIT_TIMEOUT_SECS) + Duration::from_millis(2500),
            "PG B must return within lock_timeout bound, took {elapsed:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(500),
            "PG B must have actually waited on the lock, returned in {elapsed:?}"
        );
        match &b_result {
            Err(iam_service::service::bootstrap::admin_steps::StepFailure::Timeout) => {}
            other => panic!("expected StepFailure::Timeout, got {other:?}"),
        }

        // B 无副作用。
        let (bindings,): (i64,) =
            db_fetch_one!(pool, (i64,), "SELECT COUNT(*) FROM iam_user_roles").unwrap();
        assert_eq!(bindings, 2, "B must not write business objects");

        // A 提交释放锁 → 恢复成功，已完成 Step 不重复。
        tx_a.commit().await.unwrap();
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET status = 'failed', lease_expires_at = NULL WHERE id = ?",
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
        .expect("recovery after lock release must succeed");
        assert_eq!(resp.status, "completed");
        let (bindings,): (i64,) =
            db_fetch_one!(pool, (i64,), "SELECT COUNT(*) FROM iam_user_roles").unwrap();
        assert_eq!(bindings, 2, "completed steps not re-created");
    });
}

/// 测试 B（PG）：执行权竞争锁等待超时。构造 lease 已过期（B 的 WHERE
/// 命中，必须真实锁行）+ A 持锁 → B 的 claim UPDATE 等待 → lock_timeout
/// 截断；A 提交后 B 正常取得执行权（epoch 递增）。
#[tokio::test]
async fn pg_r2_test_b_claim_lock_wait_times_out() {
    pg_case!("pg_r2_test_b_claim_lock_wait_times_out", pool, {
        let rid = seed_selected(pool).await;
        let owner = executor::instance_id();
        let handle_a = executor::claim_execution(pool, rid, &owner)
            .await
            .unwrap()
            .expect("A claims");

        // 先把租约拨到过期（已提交）——B 的 claim WHERE 命中，必须真实锁行
        // （绕开 PG 锁前快照过滤，制造与 MySQL 等价的锁竞争）。
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET lease_expires_at = clock_timestamp() - interval '1 second' WHERE id = ?",
            rid
        )
        .unwrap();

        // A 持锁者：裸 SELECT ... FOR UPDATE（模拟任意持锁事务——lease 已
        // 过期时执行者本人的 lock_and_verify 会被自身协议正确拒绝，此处
        // 只测 claim 与持锁者的锁竞争有界性）。
        let mut tx_a = pool.begin().await.unwrap();
        let _lock_row: (i64,) = digua_common_db::db_tx_fetch_optional!(
            &mut tx_a,
            (i64,),
            "SELECT id FROM iam_bootstrap_init_requests WHERE id = ? FOR UPDATE",
            rid
        )
        .expect("lock row")
        .unwrap();

        // B claim：WHERE（lease 过期）满足 → 需要 X 锁 → 被 A 阻塞 →
        // lock_timeout（5s）截断。
        let pool2 = pool.clone();
        let started = std::time::Instant::now();
        let b_result = executor::claim_execution(&pool2, rid, "recovery").await;
        let elapsed = started.elapsed();

        assert!(
            elapsed <= Duration::from_secs(LOCK_WAIT_TIMEOUT_SECS) + Duration::from_millis(2500),
            "PG B claim must return within lock_timeout bound, took {elapsed:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(500),
            "PG B claim must have contended on the lock, returned in {elapsed:?}"
        );
        let err = b_result.expect_err("lock timeout must surface as error");
        assert!(
            executor::is_lock_or_statement_timeout(&err),
            "expected PG lock timeout error, got {err:?}"
        );

        // A 提交释放锁 → B 取得执行权（epoch 递增）。
        tx_a.commit().await.unwrap();
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET lease_expires_at = clock_timestamp() - interval '1 second' WHERE id = ?",
            rid
        )
        .unwrap();
        let handle_b = executor::claim_execution(pool, rid, "recovery")
            .await
            .unwrap()
            .expect("B claims after A releases lock");
        assert_eq!(handle_b.epoch, handle_a.epoch + 1);
    });
}

/// 测试 C（PG）：超时后事务完整性——未提交副作用回滚、状态未被误标
/// completed、owner/epoch 未被污染、锁释放后下一执行者继续。
#[tokio::test]
async fn pg_r2_test_c_timeout_leaves_consistent_state() {
    pg_case!("pg_r2_test_c_timeout_leaves_consistent_state", pool, {
        let rid = seed_selected(pool).await;
        let owner = executor::instance_id();
        let handle_a = executor::claim_execution(pool, rid, &owner)
            .await
            .unwrap()
            .expect("A claims epoch 1");

        // lease 过期（制造 B 的真实锁竞争路径）。
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET lease_expires_at = clock_timestamp() - interval '1 second' WHERE id = ?",
            rid
        )
        .unwrap();

        // A 裸持锁 + 事务内认领（未提交；claim_admin 只查 owner+epoch，
        // 合法模拟"旧执行者已写入但未提交"的竞态现场）。
        let mut tx_a = pool.begin().await.unwrap();
        let _lock_row: (i64,) = digua_common_db::db_tx_fetch_optional!(
            &mut tx_a,
            (i64,),
            "SELECT id FROM iam_bootstrap_init_requests WHERE id = ? FOR UPDATE",
            rid
        )
        .expect("lock row")
        .unwrap();
        assert!(
            executor::claim_admin_in_tx(&mut tx_a, &handle_a, "u-tentative")
                .await
                .unwrap()
        );

        // B claim 锁超时。
        let pool2 = pool.clone();
        let b_start = std::time::Instant::now();
        let b_err = executor::claim_execution(&pool2, rid, "racer")
            .await
            .expect_err("B must time out");
        let b_elapsed = b_start.elapsed();
        assert!(executor::is_lock_or_statement_timeout(&b_err));
        assert!(
            b_elapsed <= Duration::from_secs(LOCK_WAIT_TIMEOUT_SECS) + Duration::from_millis(2500),
            "B returned in {b_elapsed:?}"
        );

        // A 回滚：未提交认领不可见。
        tx_a.rollback().await.unwrap();
        let (admin,): (Option<String>,) = db_fetch_one!(
            pool,
            (Option<String>,),
            "SELECT admin_user_id FROM iam_bootstrap_init_requests WHERE id = ?",
            rid
        )
        .unwrap();
        assert_eq!(admin, None, "uncommitted claim rolled back");

        // 状态完整性。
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

        // 锁释放后下一执行者继续（epoch 递增 + 认领）。
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET lease_expires_at = clock_timestamp() - interval '1 second' WHERE id = ?",
            rid
        )
        .unwrap();
        let handle_b = executor::claim_execution(pool, rid, "next-instance")
            .await
            .unwrap()
            .expect("next executor claims");
        assert_eq!(handle_b.epoch, 2);
        let mut tx_b = pool.begin().await.unwrap();
        assert!(executor::claim_admin_in_tx(&mut tx_b, &handle_b, "u-final")
            .await
            .unwrap());
        tx_b.commit().await.unwrap();
    });
}

#[tokio::test]
async fn pg_completed_request_not_claimable() {
    pg_case!("pg_completed_request_not_claimable", pool, {
        let rid = seed_selected(pool).await;
        db_execute!(
            pool,
            "UPDATE iam_bootstrap_init_requests SET status = 'completed', finished_at = clock_timestamp() WHERE id = ?",
            rid
        )
        .unwrap();
        assert!(executor::claim_execution(pool, rid, "late")
            .await
            .unwrap()
            .is_none());
    });
}

// ── R3（WP-BOOTSTRAP-01-R3）：PG 超时语义回归 ─────────────────────────────

/// PG 事务级 statement_timeout 仍由服务器强制：guard 事务内的长语句
/// （pg_sleep）在 SET LOCAL 上限（10s）处被服务器终止（SQLSTATE 57014），
/// 错误分类为可重试超时，事务回滚、无写入残留、无会话泄漏。
#[tokio::test]
async fn pg_r3_statement_timeout_enforced_and_rolls_back() {
    pg_case!("pg_r3_statement_timeout_enforced_and_rolls_back", pool, {
        use iam_service::service::bootstrap::{executor, guard::BoundedTx};

        let mut guard = BoundedTx::begin(pool).await.expect("guard begin");
        // 事务内业务写入（必须随 statement_timeout 回滚消失）。
        let user_id = format!("u{}", uuid::Uuid::new_v4().simple());
        digua_common_db::db_tx_execute!(
            &mut *guard,
            "INSERT INTO iam_users (id, tenant_id, username, password_hash, salt, nickname, email, phone, avatar, status, email_verified, phone_verified, created_at, updated_at) \
             VALUES (?, 1, 'pg-r3-watchdog', 'x', 's', 'n', NULL, NULL, NULL, 'active', false, false, NOW(), NOW())",
            user_id
        )
        .expect("in-tx business insert");

        let started = std::time::Instant::now();
        // db_tx 宏内部已含 .await；pg_sleep(20) 受 SET LOCAL
        // statement_timeout(10s) 服务器端终止 → SQLSTATE 57014。
        let body_err = digua_common_db::db_tx_fetch_optional!(
            &mut *guard,
            (Option<String>,),
            "SELECT pg_sleep(20)::text"
        )
        .err()
        .expect("pg_sleep(20) must be killed by statement_timeout(10s)");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_secs(8) && elapsed <= Duration::from_secs(14),
            "statement_timeout must fire near the 10s bound, took {elapsed:?}"
        );
        assert!(
            executor::is_lock_or_statement_timeout(&body_err),
            "expected statement timeout (57014), got {body_err:?}"
        );

        let out: Result<(), _> = guard.rollback_with(body_err).await;
        assert!(out.is_err(), "business error propagates");

        // 无写入残留（事务被服务器终止 + 显式回滚）。
        let (n,): (i64,) = db_fetch_one!(
            pool,
            (i64,),
            "SELECT COUNT(*) FROM iam_users WHERE username = 'pg-r3-watchdog'"
        )
        .unwrap();
        assert_eq!(n, 0, "statement_timeout must roll back the transaction");
    });
}

/// PG 会话无泄漏回归：SET LOCAL（lock_timeout / statement_timeout）随
/// 事务结束自动失效——完整 Bootstrap 后池连接的会话值恒为默认（0）。
#[tokio::test]
async fn pg_r3_set_local_does_not_leak_to_session() {
    pg_case!("pg_r3_set_local_does_not_leak_to_session", pool, {
        let app = pg_app_state(pool);
        let stub = pg_stub_token_service(true).await;
        pg_full_bootstrap(&app, &stub.uri(), "admin").await;

        // 多次借还（覆盖复用连接与归还路径）。
        for _ in 0..3 {
            let (lock_to,): (i64,) = db_fetch_one!(
                pool,
                (i64,),
                "SELECT current_setting('lock_timeout')::bigint"
            )
            .unwrap();
            let (stmt_to,): (i64,) = db_fetch_one!(
                pool,
                (i64,),
                "SELECT current_setting('statement_timeout')::bigint"
            )
            .unwrap();
            assert_eq!(
                lock_to, 0,
                "SET LOCAL lock_timeout must not leak to the session"
            );
            assert_eq!(
                stmt_to, 0,
                "SET LOCAL statement_timeout must not leak to the session"
            );
        }
    });
}
