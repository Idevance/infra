//! WP-LMMS-CONSUMER-BOOTSTRAP-FIX2 P1-02：V008 迁移 ⊗ rotate 并发安全
//! 在 **PostgreSQL** 方言上的全量复验（MySQL 侧见
//! `bootstrap_v008_concurrency_test.rs`，用例一一对应）。
//!
//! 确定性验证（无 sleep 制造竞态——所有"阻塞"断言由行锁保证）：
//! A（锁内读看到 rotate 后权威值）/ A-block（迁移函数真实申请行锁）/
//! A'（run_rust_step ⊗ rotate 并发终态不变式）/ FIX4（真实 ops::rotate 与 V008 的双等待交错）/
//! B（grace `#old` 行处理）/
//! C（重复迁移不变）/ D（多 owner 独立映射）。
//!
//! 走 **`TEST_PG_URL` 外部容器模式**（本环境 testcontainers 不可用）。
//! 无该变量时打印 `[skip]` 并直接返回，不失败。

#![cfg(feature = "postgres")]

mod common;

use idevance_common_db::{
    db_execute, db_fetch_all, db_fetch_optional, db_tx_execute, db_tx_fetch_optional,
};
use token_service::db::{run_rust_step, RustMigrationStep};
use token_service::models::bootstrap_token as bt;
use token_service::routes::bootstrap_token_admin as admin;

fn service_actor() -> bt::Actor {
    bt::Actor::Service {
        subject: "v008-race-test".into(),
    }
}

// ── PG 夹具（与 bootstrap_token_admin_pg_test.rs 同口径）────────────────────

fn test_pg_url() -> Option<String> {
    match std::env::var("TEST_PG_URL") {
        Ok(url) if !url.trim().is_empty() => Some(url),
        _ => {
            eprintln!("[token_v008_conc_pg] TEST_PG_URL not set — skipped");
            None
        }
    }
}

fn with_db(url: &str, db_name: &str) -> String {
    let (base, _old) = url
        .rsplit_once('/')
        .expect("TEST_PG_URL must contain a /db");
    format!("{base}/{db_name}")
}

/// 建一个唯一数据库并返回连到它的 `DbPool`（已跑完 migrations；4 连接——
/// 并发用例需要迁移 / rotate / 测试事务同时各占一条）。
async fn fresh_pool() -> Option<token_service::db::DbPool> {
    let url = test_pg_url()?;
    let db_name = format!(
        "test_token_v008c_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );

    let admin = sqlx::PgPool::connect(&url).await.expect("admin connect pg");
    sqlx::query(&format!("CREATE DATABASE \"{db_name}\""))
        .execute(&admin)
        .await
        .expect("create test database");
    admin.close().await;

    let pool = idevance_common_db::init_pool_with(&with_db(&url, &db_name), 4)
        .await
        .expect("init_pool on fresh pg db");
    token_service::db::ensure_schema(&pool)
        .await
        .expect("ensure_schema on pg");
    Some(pool)
}

macro_rules! pg_case {
    ($pool:expr, $body:expr) => {
        match fresh_pool().await {
            // 不显式 close：DbPool 无 close 方法；drop 时连接自然释放，
            // 测试库靠 admin 连接另建、由 CI/本地清理脚本统一回收。
            Some(p) => $body(p).await,
            None => return,
        }
    };
}

// ── 共享断言 / 夹具（与 MySQL 版同语义）─────────────────────────────────────

async fn insert_plaintext(pool: &token_service::db::DbPool, owner: &str, plain: &str) {
    db_execute!(
        pool,
        "INSERT INTO token_bootstrap_tokens (owner, token_hash, status) \
         VALUES (?, ?, 'active')",
        owner,
        plain
    )
    .expect("insert plaintext row");
}

async fn stored_hash(pool: &token_service::db::DbPool, owner: &str) -> Option<String> {
    let row: Option<(String,)> = db_fetch_optional!(
        pool,
        (String,),
        "SELECT token_hash FROM token_bootstrap_tokens WHERE owner = ?",
        owner
    )
    .expect("query token_hash");
    row.map(|(h,)| h)
}

async fn all_rows_sorted(pool: &token_service::db::DbPool) -> Vec<(String, String)> {
    db_fetch_all!(
        pool,
        (String, String),
        "SELECT owner, token_hash FROM token_bootstrap_tokens ORDER BY owner"
    )
    .expect("fetch all rows")
}

/// 直接观测 PostgreSQL pg_stat_activity.wait_event_type=Lock；不把任务未完成误当成锁等待。
async fn wait_for_db_lock_wait<T>(
    pool: &token_service::db::DbPool,
    handle: &tokio::task::JoinHandle<T>,
    min_waiters: u64,
) {
    let pg = pool.as_postgres().expect("PostgreSQL pool");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() AND wait_event_type = 'Lock' AND query LIKE '%token_bootstrap_tokens%'"
        ).fetch_one(pg).await.expect("observe PostgreSQL lock wait");
        if waiting >= min_waiters as i64 {
            return;
        }
        assert!(
            !handle.is_finished(),
            "migration completed without entering the expected PostgreSQL lock wait"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for PostgreSQL to report the migration lock wait"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

// ── 场景 A ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn pg_v008_locked_read_sees_rotated_value_not_stale() {
    pg_case!(pool, |pool: token_service::db::DbPool| async move {
        insert_plaintext(&pool, "race-svc", "legacy-plain").await;

        let mut mig_tx = pool.begin().await.expect("begin mig tx");
        let read: Option<(String,)> = db_tx_fetch_optional!(
            &mut mig_tx,
            (String,),
            "SELECT token_hash FROM token_bootstrap_tokens WHERE owner = ? FOR UPDATE",
            "race-svc"
        )
        .expect("locked read");
        assert_eq!(read.expect("row exists").0, "legacy-plain");

        let rotated_digest = bt::digest_token("sim-rotated-token");
        db_tx_execute!(
            &mut mig_tx,
            "UPDATE token_bootstrap_tokens SET token_hash = ? WHERE owner = ?",
            rotated_digest.clone(),
            "race-svc"
        )
        .expect("simulate rotate write");

        let pool2 = pool.clone();
        let mig = tokio::spawn(async move {
            token_service::db::run_rust_step(&pool2, RustMigrationStep::V008BootstrapTokenDigest)
                .await
                .expect("v008 rust step")
        });
        wait_for_db_lock_wait(&pool, &mig, 1).await;

        mig_tx.commit().await.expect("commit rotate simulation");
        mig.await.expect("migration completes after commit");
        assert_eq!(
            stored_hash(&pool, "race-svc").await.as_deref(),
            Some(rotated_digest.as_str()),
            "migration must NOT overwrite the rotated credential with a stale digest"
        );
        assert_eq!(
            bt::find_active_owner_by_token(&pool, "sim-rotated-token")
                .await
                .expect("auth")
                .as_deref(),
            Some("race-svc")
        );
        assert_eq!(
            bt::find_active_owner_by_token(&pool, "legacy-plain")
                .await
                .expect("auth old"),
            None
        );
    });
}

// ── 场景 A-block ────────────────────────────────────────────────────────────

#[tokio::test]
async fn pg_v008_conversion_actually_takes_row_locks() {
    pg_case!(pool, |pool: token_service::db::DbPool| async move {
        insert_plaintext(&pool, "lock-svc", "legacy-plain").await;

        let mut hold_tx = pool.begin().await.expect("begin hold tx");
        db_tx_fetch_optional!(
            &mut hold_tx,
            (String,),
            "SELECT token_hash FROM token_bootstrap_tokens WHERE owner = ? FOR UPDATE",
            "lock-svc"
        )
        .expect("lock the row");

        let pool2 = pool.clone();
        let mig = tokio::spawn(async move {
            token_service::db::v008_convert_owners_locked(&pool2, &["lock-svc".to_string()])
                .await
                .expect("convert under lock")
        });
        wait_for_db_lock_wait(&pool, &mig, 1).await;

        hold_tx.commit().await.expect("release lock");
        let converted = mig.await.expect("convert completes after commit");
        assert_eq!(converted, 1);
        assert_eq!(
            stored_hash(&pool, "lock-svc").await.as_deref(),
            Some(bt::digest_token("legacy-plain").as_str())
        );
    });
}

// ── 场景 A' ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn pg_v008_full_run_concurrent_with_rotate_keeps_both_credentials() {
    pg_case!(pool, |pool: token_service::db::DbPool| async move {
        insert_plaintext(&pool, "join-svc", "join-old-plain").await;

        let pool2 = pool.clone();
        let mig = tokio::spawn(async move {
            run_rust_step(&pool2, RustMigrationStep::V008BootstrapTokenDigest)
                .await
                .expect("v008 rust step")
        });
        let pool3 = pool.clone();
        let rot = tokio::spawn(async move {
            admin::ops::rotate(&pool3, "join-svc", 3600, &service_actor(), "req-join-race")
                .await
                .expect("rotate during migration")
        });

        let (_, rotated) = tokio::join!(mig, rot);
        let rotated = rotated.expect("rotate ok");

        let main_hash = stored_hash(&pool, "join-svc").await.expect("main row");
        let old_hash = stored_hash(&pool, "join-svc#old").await.expect("#old row");
        assert_eq!(main_hash, bt::digest_token(&rotated.token));
        assert_eq!(old_hash, bt::digest_token("join-old-plain"));
        assert_eq!(
            bt::find_active_owner_by_token(&pool, &rotated.token)
                .await
                .expect("auth new")
                .as_deref(),
            Some("join-svc")
        );
        assert_eq!(
            bt::find_active_owner_by_token(&pool, "join-old-plain")
                .await
                .expect("auth old-in-grace")
                .as_deref(),
            Some("join-svc#old")
        );
        for (owner, hash) in all_rows_sorted(&pool).await {
            assert!(bt::is_sha256_digest(&hash), "row {owner} must be digest");
        }
    });
}

// ── FIX4：真实 ops::rotate 与迁移的确定性交错 ────────────────────────────────

#[tokio::test]
async fn pg_v008_parent_first_order_with_real_rotate_path() {
    pg_case!(pool, |pool: token_service::db::DbPool| async move {
        insert_plaintext(&pool, "real-rotate-svc", &bt::digest_token("current-token")).await;
        insert_plaintext(&pool, "real-rotate-svc#old", "stale-grace-token").await;

        let mut hold_parent = pool.begin().await.expect("begin parent holder");
        db_tx_fetch_optional!(
            &mut hold_parent,
            (String,),
            "SELECT token_hash FROM token_bootstrap_tokens WHERE owner = ? FOR UPDATE",
            "real-rotate-svc"
        )
        .expect("hold parent row");

        let rotate_pool = pool.clone();
        let rotate = tokio::spawn(async move {
            admin::ops::rotate(
                &rotate_pool,
                "real-rotate-svc",
                3600,
                &service_actor(),
                "req-fix4-real-rotate",
            )
            .await
            .expect("real ops::rotate")
        });
        wait_for_db_lock_wait(&pool, &rotate, 1).await;

        let migration_pool = pool.clone();
        let migration = tokio::spawn(async move {
            run_rust_step(&migration_pool, RustMigrationStep::V008BootstrapTokenDigest)
                .await
                .expect("V008 migration")
        });
        wait_for_db_lock_wait(&pool, &migration, 2).await;

        hold_parent.commit().await.expect("release parent lock");
        let rotated = rotate.await.expect("rotate task");
        migration.await.expect("migration task");

        assert_eq!(
            stored_hash(&pool, "real-rotate-svc").await.as_deref(),
            Some(bt::digest_token(&rotated.token).as_str())
        );
        assert_eq!(
            stored_hash(&pool, "real-rotate-svc#old").await.as_deref(),
            Some(bt::digest_token("current-token").as_str())
        );
        assert_eq!(
            bt::find_active_owner_by_token(&pool, &rotated.token)
                .await
                .expect("auth new")
                .as_deref(),
            Some("real-rotate-svc")
        );
        assert_eq!(
            bt::find_active_owner_by_token(&pool, "current-token")
                .await
                .expect("auth grace")
                .as_deref(),
            Some("real-rotate-svc#old")
        );
        assert_eq!(
            bt::find_active_owner_by_token(&pool, "stale-grace-token")
                .await
                .expect("auth stale grace"),
            None
        );
    });
}

// ── 场景 A-deadlock：主行已摘要、#old 仍明文时，迁移必须先锁主行 ────────

#[tokio::test]
async fn pg_v008_locks_parent_before_plaintext_grace_row() {
    pg_case!(pool, |pool: token_service::db::DbPool| async move {
        insert_plaintext(&pool, "ordered-svc", &bt::digest_token("current-token")).await;
        insert_plaintext(&pool, "ordered-svc#old", "legacy-grace-token").await;

        // 模拟 rotate 已取得主行锁、尚未搬运 #old 的关键窗口。
        let mut rotate_tx = pool.begin().await.expect("begin rotate tx");
        db_tx_fetch_optional!(
            &mut rotate_tx,
            (String,),
            "SELECT token_hash FROM token_bootstrap_tokens WHERE owner = ? FOR UPDATE",
            "ordered-svc"
        )
        .expect("lock parent row");

        let pool2 = pool.clone();
        let migration = tokio::spawn(async move {
            run_rust_step(&pool2, RustMigrationStep::V008BootstrapTokenDigest)
                .await
                .expect("V008 must wait for parent before touching #old")
        });
        wait_for_db_lock_wait(&pool, &migration, 1).await;

        // rotate(grace>0) 的数据库效果：#old 接收旧主行摘要，主行换新摘要。
        db_tx_execute!(
            &mut rotate_tx,
            "DELETE FROM token_bootstrap_tokens WHERE owner = ?",
            "ordered-svc#old"
        )
        .expect("replace old grace row");
        db_tx_execute!(
            &mut rotate_tx,
            "INSERT INTO token_bootstrap_tokens (owner, token_hash, status, expires_at) VALUES (?, ?, 'active', ?)",
            "ordered-svc#old",
            bt::digest_token("current-token"),
            chrono::Utc::now() + chrono::Duration::seconds(3600)
        )
        .expect("insert rotated grace row");
        db_tx_execute!(
            &mut rotate_tx,
            "UPDATE token_bootstrap_tokens SET token_hash = ?, updated_at = ? WHERE owner = ?",
            bt::digest_token("new-token"),
            chrono::Utc::now(),
            "ordered-svc"
        )
        .expect("update rotated parent");
        rotate_tx.commit().await.expect("commit rotate");

        migration.await.expect("migration completes after rotate");
        assert_eq!(
            stored_hash(&pool, "ordered-svc").await.as_deref(),
            Some(bt::digest_token("new-token").as_str())
        );
        assert_eq!(
            stored_hash(&pool, "ordered-svc#old").await.as_deref(),
            Some(bt::digest_token("current-token").as_str())
        );
    });
}

// ── 场景 B ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn pg_v008_after_rotate_preserves_new_and_grace_credentials() {
    pg_case!(pool, |pool: token_service::db::DbPool| async move {
        insert_plaintext(&pool, "grace-svc", "grace-old-plain").await;

        let rotated = admin::ops::rotate(&pool, "grace-svc", 3600, &service_actor(), "req-b")
            .await
            .expect("rotate ok");
        let old_before = stored_hash(&pool, "grace-svc#old").await.expect("#old row");
        assert_eq!(
            old_before, "grace-old-plain",
            "pre-V008 #old holds plaintext"
        );

        run_rust_step(&pool, RustMigrationStep::V008BootstrapTokenDigest)
            .await
            .expect("V008 after rotate");

        assert_eq!(
            bt::find_active_owner_by_token(&pool, &rotated.token)
                .await
                .expect("auth new")
                .as_deref(),
            Some("grace-svc")
        );
        assert_eq!(
            bt::find_active_owner_by_token(&pool, "grace-old-plain")
                .await
                .expect("auth old within grace")
                .as_deref(),
            Some("grace-svc#old")
        );
        for (owner, hash) in all_rows_sorted(&pool).await {
            assert!(
                bt::is_sha256_digest(&hash),
                "row {owner} must store a digest, not plaintext"
            );
        }
    });
}

// ── 场景 C ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn pg_v008_repeated_runs_leave_data_unchanged() {
    pg_case!(pool, |pool: token_service::db::DbPool| async move {
        insert_plaintext(&pool, "idem-a", "plain-a").await;
        insert_plaintext(&pool, "idem-b", "plain-b").await;
        insert_plaintext(&pool, "idem-a#old", "plain-a-old").await;
        insert_plaintext(&pool, "idem-c", &bt::digest_token("plain-c")).await;

        run_rust_step(&pool, RustMigrationStep::V008BootstrapTokenDigest)
            .await
            .expect("V008 pass 1");
        let after_first = all_rows_sorted(&pool).await;
        assert_eq!(after_first.len(), 4);
        for (owner, hash) in &after_first {
            assert!(bt::is_sha256_digest(hash), "row {owner} must be digest");
        }

        run_rust_step(&pool, RustMigrationStep::V008BootstrapTokenDigest)
            .await
            .expect("V008 pass 2");
        let after_second = all_rows_sorted(&pool).await;
        assert_eq!(after_first, after_second);

        run_rust_step(&pool, RustMigrationStep::V008BootstrapTokenDigest)
            .await
            .expect("V008 pass 3");
        assert_eq!(all_rows_sorted(&pool).await, after_first);

        for (owner, plain) in [("idem-a", "plain-a"), ("idem-b", "plain-b")] {
            let resolved = bt::find_active_owner_by_token(&pool, plain)
                .await
                .expect("auth");
            assert_eq!(resolved.as_deref(), Some(owner));
        }
    });
}

// ── 场景 D ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn pg_v008_multi_owner_rows_map_independently() {
    pg_case!(pool, |pool: token_service::db::DbPool| async move {
        let rows = [
            ("multi-a", "plain-a"),
            ("multi-b", "plain-b"),
            ("multi-c", "plain-c"),
            ("multi-b#old", "plain-b-old"),
        ];
        for (owner, plain) in rows {
            insert_plaintext(&pool, owner, plain).await;
        }

        run_rust_step(&pool, RustMigrationStep::V008BootstrapTokenDigest)
            .await
            .expect("V008 multi owner");

        for (owner, plain) in rows {
            let hash = stored_hash(&pool, owner).await.expect("row exists");
            assert_eq!(
                hash,
                bt::digest_token(plain),
                "row {owner} must hold the digest of its own plaintext"
            );
        }
        for (owner, plain) in rows {
            let resolved = bt::find_active_owner_by_token(&pool, plain)
                .await
                .expect("auth")
                .expect("must authenticate");
            assert_eq!(resolved, owner);
        }
    });
}

#[tokio::test]
async fn pg_v008_converts_legacy_64_hex_plaintext_without_format_ambiguity() {
    pg_case!(pool, |pool: token_service::db::DbPool| async move {
        let plain = "a".repeat(64);
        insert_plaintext(&pool, "hex-legacy-owner", &plain).await;
        run_rust_step(&pool, RustMigrationStep::V008BootstrapTokenDigest)
            .await
            .expect("V008 must treat 64-hex as plaintext, not as an existing digest");
        let stored = stored_hash(&pool, "hex-legacy-owner")
            .await
            .expect("migrated row exists");
        assert_eq!(stored, bt::digest_token(&plain));
        assert!(bt::is_sha256_digest(&stored));
        assert_eq!(
            bt::find_active_owner_by_token(&pool, &plain)
                .await
                .expect("authentication lookup")
                .as_deref(),
            Some("hex-legacy-owner")
        );
    });
}
