//! WP-LMMS-CONSUMER-BOOTSTRAP-FIX2 P1-02：V008 迁移 ⊗ rotate 并发安全。
//!
//! 确定性验证（无 sleep 制造竞态——所有"阻塞"断言由行锁保证，轮询只观测）：
//! - A：迁移的锁内读看到的是**锁释放后的权威值**——rotate 的写入发生在
//!   迁移读之后、提交之前时，迁移不得覆盖（丢失更新窗口已闭合）。
//!   实现若回归为「无锁读 + 直接 UPDATE」，本用例确定性失败。
//! - A-block：迁移函数真实申请行锁——测试事务持锁期间函数无法完成
//!   （锁语义在 DB 层真实生效，非纸面声明）。
//! - A'：真实 `run_rust_step(V008)` 与 `ops::rotate(grace>0)` 并发，
//!   两种交错序的最终态一致（main=digest(new)、#old=digest(old)）。
//! - B：rotate(grace>0) 后跑 V008：新旧 token 均认证、全表无明文。
//! - C：重复迁移：全表快照逐字节一致、认证结果一致。
//! - D：多 owner：各行映射到自身明文的摘要，无交叉覆盖。
//! - FIX4：真实 ops::rotate 先排队等待 parent，再启动 V008，观测两个数据库锁等待后释放 parent。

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

/// 直接插入 pre-V008 形态的**明文**行（绕过 seed 的摘要化）。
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

/// 直接观测 InnoDB 当前事务锁等待；不把任务尚未完成误当成数据库锁等待。
async fn wait_for_db_lock_wait<T>(
    pool: &token_service::db::DbPool,
    handle: &tokio::task::JoinHandle<T>,
    min_waiters: u64,
) {
    let mysql = pool.as_mysql().expect("MySQL pool");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*)
            FROM performance_schema.data_lock_waits AS waits
            JOIN performance_schema.data_locks AS requested
              ON requested.ENGINE = waits.ENGINE
             AND requested.ENGINE_LOCK_ID = waits.REQUESTING_ENGINE_LOCK_ID
            WHERE requested.OBJECT_SCHEMA = DATABASE()
              AND requested.OBJECT_NAME = 'token_bootstrap_tokens'
              AND requested.LOCK_STATUS = 'WAITING'
            "#,
        )
        .fetch_one(mysql)
        .await
        .expect("observe InnoDB data_lock_waits");
        if waiting >= min_waiters as i64 {
            return;
        }
        assert!(
            !handle.is_finished(),
            "migration completed without entering the expected InnoDB lock wait"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for InnoDB to report the migration lock wait"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

// ── 场景 A：迁移读取旧 token → rotate 写入 → 迁移继续 → 不得覆盖 ────────────

#[tokio::test]
async fn v008_locked_read_sees_rotated_value_not_stale() {
    let pool = common::spawn_mysql().await;
    insert_plaintext(&pool, "race-svc", "legacy-plain").await;

    // 模拟「迁移读取阶段」：测试事务以与迁移相同的语句锁内读。
    let mut mig_tx = pool.begin().await.expect("begin mig tx");
    let read: Option<(String,)> = db_tx_fetch_optional!(
        &mut mig_tx,
        (String,),
        "SELECT token_hash FROM token_bootstrap_tokens WHERE owner = ? FOR UPDATE",
        "race-svc"
    )
    .expect("locked read");
    assert_eq!(
        read.expect("row exists").0,
        "legacy-plain",
        "pre-V008 value"
    );

    // 模拟「rotate 写入」（同一事务内、未提交——对迁移连接不可见）。
    let rotated_digest = bt::digest_token("sim-rotated-token");
    db_tx_execute!(
        &mut mig_tx,
        "UPDATE token_bootstrap_tokens SET token_hash = ? WHERE owner = ?",
        rotated_digest.clone(),
        "race-svc"
    )
    .expect("simulate rotate write");

    // 迁移函数（独立连接）此时必然阻塞在行锁上。
    let pool2 = pool.clone();
    let mig = tokio::spawn(async move {
        token_service::db::run_rust_step(&pool2, RustMigrationStep::V008BootstrapTokenDigest)
            .await
            .expect("v008 rust step")
    });
    wait_for_db_lock_wait(&pool, &mig, 1).await;

    // rotate 写入提交 → 迁移继续执行：锁内重读必须看到**新值**并跳过。
    mig_tx.commit().await.expect("commit rotate simulation");

    mig.await.expect("migration completes after commit");
    assert_eq!(
        stored_hash(&pool, "race-svc").await.as_deref(),
        Some(rotated_digest.as_str()),
        "migration must NOT overwrite the rotated credential with a stale digest"
    );

    // 新 token 仍可认证（grace 语义见场景 B）。
    assert_eq!(
        bt::find_active_owner_by_token(&pool, "sim-rotated-token")
            .await
            .expect("auth")
            .as_deref(),
        Some("race-svc")
    );
    // 旧明文已不在库中（被 rotate 覆盖 + 迁移未回写）。
    assert_eq!(
        bt::find_active_owner_by_token(&pool, "legacy-plain")
            .await
            .expect("auth old"),
        None
    );
}

// ── 场景 A-block：迁移函数真实申请行锁 ──────────────────────────────────────

#[tokio::test]
async fn v008_conversion_actually_takes_row_locks() {
    let pool = common::spawn_mysql().await;
    insert_plaintext(&pool, "lock-svc", "legacy-plain").await;

    // 测试事务持锁（migration 想转这行必须等它提交）。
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
    assert_eq!(converted, 1, "the plaintext row must be converted");
    assert_eq!(
        stored_hash(&pool, "lock-svc").await.as_deref(),
        Some(bt::digest_token("legacy-plain").as_str())
    );
}

// ── 场景 A'：真实迁移与 rotate 并发（tokio::join，最终态不变式） ────────────

#[tokio::test]
async fn v008_full_run_concurrent_with_rotate_keeps_both_credentials() {
    let pool = common::spawn_mysql().await;
    insert_plaintext(&pool, "join-svc", "join-old-plain").await;

    let pool2 = pool.clone();
    let mig = tokio::spawn(async move {
        run_rust_step(&pool2, RustMigrationStep::V008BootstrapTokenDigest)
            .await
            .expect("v008 rust step")
    });
    // rotate(grace=3600)：无论它先于 / 后于迁移提交，最终态必须相同。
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
    // 两种交错序收敛到同一终态——这正是"无丢失更新"的确定性不变式。
    assert_eq!(
        main_hash,
        bt::digest_token(&rotated.token),
        "main row must hold the rotated credential's digest"
    );
    assert_eq!(
        old_hash,
        bt::digest_token("join-old-plain"),
        "grace row must hold the original credential's digest"
    );
    // 新旧 token 都能认证（旧 token 在宽限期内）。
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
    // 全表无明文残留。
    for (owner, hash) in all_rows_sorted(&pool).await {
        assert!(
            bt::is_sha256_digest(&hash),
            "row {owner} must store a digest"
        );
    }
}

// ── FIX4：真实 ops::rotate 与迁移的确定性交错 ────────────────────────────────

#[tokio::test]
async fn v008_parent_first_order_with_real_rotate_path() {
    let pool = common::spawn_mysql().await;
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
}

// ── 场景 A-deadlock：主行已摘要、#old 仍明文时，迁移必须先锁主行 ────────

#[tokio::test]
async fn v008_locks_parent_before_plaintext_grace_row() {
    let pool = common::spawn_mysql().await;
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
}

// ── 场景 B：rotate(grace>0) → V008 → 新旧凭证均可用、无明文 ─────────────────

#[tokio::test]
async fn v008_after_rotate_preserves_new_and_grace_credentials() {
    let pool = common::spawn_mysql().await;
    insert_plaintext(&pool, "grace-svc", "grace-old-plain").await;

    // pre-V008 形态的 rotate：main=明文 → rotate 后 main=digest(new)、
    // #old=旧明文（pre-V008 搬运的是原值）。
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

    // 新 token 与宽限期旧 token 都能正确认证。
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
    // DB 存摘要而非明文（含 #old 行）。
    let main_hash = stored_hash(&pool, "grace-svc").await.expect("main row");
    let old_hash = stored_hash(&pool, "grace-svc#old").await.expect("#old row");
    assert_eq!(main_hash, bt::digest_token(&rotated.token));
    assert_eq!(old_hash, bt::digest_token("grace-old-plain"));
    for (owner, hash) in all_rows_sorted(&pool).await {
        assert!(
            bt::is_sha256_digest(&hash),
            "row {owner} must store a digest, not plaintext"
        );
    }
}

// ── 场景 C：重复迁移 ────────────────────────────────────────────────────────

#[tokio::test]
async fn v008_repeated_runs_leave_data_unchanged() {
    let pool = common::spawn_mysql().await;
    insert_plaintext(&pool, "idem-a", "plain-a").await;
    insert_plaintext(&pool, "idem-b", "plain-b").await;
    insert_plaintext(&pool, "idem-a#old", "plain-a-old").await;
    // 一行已是摘要（混合状态）。
    insert_plaintext(&pool, "idem-c", &bt::digest_token("plain-c")).await;

    run_rust_step(&pool, RustMigrationStep::V008BootstrapTokenDigest)
        .await
        .expect("V008 pass 1");
    let after_first = all_rows_sorted(&pool).await;
    // pass 1 已把三行明文转摘要。
    assert_eq!(after_first.len(), 4);
    for (owner, hash) in &after_first {
        assert!(bt::is_sha256_digest(hash), "row {owner} must be digest");
    }

    run_rust_step(&pool, RustMigrationStep::V008BootstrapTokenDigest)
        .await
        .expect("V008 pass 2");
    let after_second = all_rows_sorted(&pool).await;
    assert_eq!(
        after_first, after_second,
        "re-running V008 must not change any stored value"
    );

    run_rust_step(&pool, RustMigrationStep::V008BootstrapTokenDigest)
        .await
        .expect("V008 pass 3");
    assert_eq!(
        all_rows_sorted(&pool).await,
        after_first,
        "third run must be a no-op as well"
    );

    // 认证结果在重复迁移前后一致。
    for (owner, plain) in [("idem-a", "plain-a"), ("idem-b", "plain-b")] {
        let resolved = bt::find_active_owner_by_token(&pool, plain)
            .await
            .expect("auth");
        assert_eq!(resolved.as_deref(), Some(owner));
    }
}

// ── 场景 D：多 owner 独立映射 ───────────────────────────────────────────────

#[tokio::test]
async fn v008_multi_owner_rows_map_independently() {
    let pool = common::spawn_mysql().await;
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

    // 每行 = 自身明文的摘要，无交叉覆盖 / 错位映射。
    for (owner, plain) in rows {
        let hash = stored_hash(&pool, owner).await.expect("row exists");
        assert_eq!(
            hash,
            bt::digest_token(plain),
            "row {owner} must hold the digest of its own plaintext"
        );
    }
    // 认证面逐 owner 命中各自 owner。
    for (owner, plain) in rows {
        let resolved = bt::find_active_owner_by_token(&pool, plain)
            .await
            .expect("auth")
            .expect("must authenticate");
        assert_eq!(resolved, owner);
    }
}
