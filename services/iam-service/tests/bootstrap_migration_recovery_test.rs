//! V011 / V012 迁移部分执行恢复验证（WP-BOOTSTRAP-01-SIMPLIFY-FIX-R1）。
//!
//! 证明 `ensure_schema` 在「脚本部分执行后重跑」能补齐缺失对象且不破坏
//! 既有数据：
//!
//! 1. V011 表已存在但索引缺失（建表成功、建索引失败的中断现场）→ 重跑
//!    补齐索引 + 哨兵表；
//! 2. V012 列已存在但唯一索引缺失 → 重跑补齐索引（列存在不再视为整个
//!    迁移完成）；
//! 3. V012 列与索引都缺失 → 重跑全部补齐；
//! 4. 全新库 / 重复执行 → 幂等，既有数据不受影响。
//!
//! MySQL 走共享 fixture（`TEST_MYSQL_HOST/PORT`），PG 走 `TEST_PG_URL`
//! 外部容器模式（未设时 `[skip]` 放行）——与 bootstrap_pg_test 同约定。
//! 破坏现场直接用 DDL 模拟（DROP INDEX / DROP COLUMN / DROP 哨兵），
//! 重跑走生产入口 `iam_service::db::ensure_schema`。

mod common;

// ── MySQL ────────────────────────────────────────────────────────────────

async fn mysql_table_exists(p: &sqlx::MySqlPool, table: &str) -> bool {
    let (n,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM information_schema.tables \
         WHERE table_schema = DATABASE() AND table_name = ?",
    )
    .bind(table)
    .fetch_one(p)
    .await
    .expect("probe table");
    n > 0
}

async fn mysql_column_exists(p: &sqlx::MySqlPool, table: &str, column: &str) -> bool {
    let (n,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM information_schema.columns \
         WHERE table_schema = DATABASE() AND table_name = ? AND column_name = ?",
    )
    .bind(table)
    .bind(column)
    .fetch_one(p)
    .await
    .expect("probe column");
    n > 0
}

async fn mysql_index_exists(p: &sqlx::MySqlPool, table: &str, index: &str) -> bool {
    let (n,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM information_schema.statistics \
         WHERE table_schema = DATABASE() AND table_name = ? AND index_name = ?",
    )
    .bind(table)
    .bind(index)
    .fetch_one(p)
    .await
    .expect("probe index");
    n > 0
}

async fn mysql_ddl(p: &sqlx::MySqlPool, sql: &str) {
    sqlx::query(sql).execute(p).await.expect("run ddl");
}

#[tokio::test]
async fn mysql_v011_recovers_when_table_exists_but_index_missing() {
    let h = common::spawn_mysql().await;
    let p = &h.pool;

    // 模拟中断现场：表已建、索引与哨兵缺失（旧 marker 语义下 V011 会被
    // 整段跳过，索引永久缺失——本测试证明哨兵 + 条件执行修复该场景）。
    mysql_ddl(
        p,
        "ALTER TABLE iam_bootstrap_init_requests DROP INDEX idx_iam_bootstrap_init_requests_status",
    )
    .await;
    mysql_ddl(p, "DROP TABLE IF EXISTS iam_migration_v011_applied").await;
    // 同时放一行业务数据，验证重跑不破坏既有数据。
    mysql_ddl(
        p,
        "INSERT INTO iam_bootstrap_init_requests (status, started_at, updated_at) \
         VALUES ('running', NOW(6), NOW(6))",
    )
    .await;

    iam_service::db::ensure_schema(&idevance_common_db::DbPool::from(h.pool.clone()))
        .await
        .expect("ensure_schema must recover V011");

    assert!(
        mysql_index_exists(
            p,
            "iam_bootstrap_init_requests",
            "idx_iam_bootstrap_init_requests_status"
        )
        .await,
        "V011 index must be recreated"
    );
    assert!(
        mysql_table_exists(p, "iam_migration_v011_applied").await,
        "V011 sentinel must be created after full recovery"
    );
    let (rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM iam_bootstrap_init_requests")
        .fetch_one(p)
        .await
        .expect("count rows");
    assert_eq!(rows, 1, "existing data must survive recovery");
}

#[tokio::test]
async fn mysql_v012_recovers_when_index_missing_and_when_column_missing() {
    let h = common::spawn_mysql().await;
    let p = &h.pool;

    // 现场一：列已存在但唯一索引缺失（ADD COLUMN 成功、CREATE UNIQUE
    // INDEX 失败——修复前重跑会在 ADD COLUMN 处直接报错）。
    mysql_ddl(
        p,
        "ALTER TABLE iam_bootstrap_init_requests DROP INDEX uk_iam_bootstrap_admin_user",
    )
    .await;
    mysql_ddl(p, "DROP TABLE IF EXISTS iam_migration_v012_applied").await;

    iam_service::db::ensure_schema(&idevance_common_db::DbPool::from(h.pool.clone()))
        .await
        .expect("ensure_schema must recover index-only missing");
    assert!(
        mysql_index_exists(
            p,
            "iam_bootstrap_init_requests",
            "uk_iam_bootstrap_admin_user"
        )
        .await,
        "unique index must be recreated when only it is missing"
    );
    assert!(mysql_table_exists(p, "iam_migration_v012_applied").await);

    // 现场二：列与索引都缺失，重跑全部补齐。
    mysql_ddl(
        p,
        "ALTER TABLE iam_bootstrap_init_requests DROP INDEX uk_iam_bootstrap_admin_user",
    )
    .await;
    mysql_ddl(
        p,
        "ALTER TABLE iam_bootstrap_init_requests DROP COLUMN admin_user_id",
    )
    .await;
    mysql_ddl(p, "DROP TABLE IF EXISTS iam_migration_v012_applied").await;

    iam_service::db::ensure_schema(&idevance_common_db::DbPool::from(h.pool.clone()))
        .await
        .expect("ensure_schema must recover column + index");
    assert!(
        mysql_column_exists(p, "iam_bootstrap_init_requests", "admin_user_id").await,
        "column must be re-added"
    );
    assert!(
        mysql_index_exists(
            p,
            "iam_bootstrap_init_requests",
            "uk_iam_bootstrap_admin_user"
        )
        .await,
        "unique index must be recreated"
    );
    assert!(mysql_table_exists(p, "iam_migration_v012_applied").await);
}

#[tokio::test]
async fn mysql_ensure_schema_is_idempotent_on_fresh_and_migrated_db() {
    let h = common::spawn_mysql().await;
    let p = &h.pool;
    let pool = idevance_common_db::DbPool::from(h.pool.clone());

    // spawn 已跑过一次完整 ensure_schema；连续重跑不报错、对象不重复。
    iam_service::db::ensure_schema(&pool)
        .await
        .expect("second ensure_schema");
    iam_service::db::ensure_schema(&pool)
        .await
        .expect("third ensure_schema");

    let (n,): (i64,) = sqlx::query_as(
        "SELECT COUNT(DISTINCT INDEX_NAME) FROM information_schema.statistics \
         WHERE table_schema = DATABASE() AND table_name = 'iam_bootstrap_init_requests'",
    )
    .fetch_one(p)
    .await
    .expect("count indexes");
    // PRIMARY + idx_iam_bootstrap_init_requests_status + uk_iam_bootstrap_admin_user。
    assert_eq!(n, 3, "no duplicate indexes may be created: {n}");
}

// ── PostgreSQL ───────────────────────────────────────────────────────────

#[cfg(feature = "postgres")]
mod pg {
    use idevance_common_db::{db_execute, DbPool};

    fn test_pg_url() -> Option<String> {
        match std::env::var("TEST_PG_URL") {
            Ok(url) if !url.trim().is_empty() => Some(url),
            _ => {
                eprintln!("[bootstrap_migration_recovery_pg] TEST_PG_URL not set — skipped");
                None
            }
        }
    }

    async fn fresh_pg_db() -> Option<DbPool> {
        let url = test_pg_url()?;
        let db_name = format!(
            "test_iam_mig_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        );
        let admin = sqlx::PgPool::connect(&url).await.expect("admin connect pg");
        sqlx::query(&format!("CREATE DATABASE \"{db_name}\""))
            .execute(&admin)
            .await
            .expect("create test database");
        admin.close().await;
        let (base, _) = url.rsplit_once('/').expect("TEST_PG_URL must contain /db");
        let pool = idevance_common_db::init_pool_with(&format!("{base}/{db_name}"), 5)
            .await
            .expect("connect fresh pg db");
        // 直接用生产入口建全部 schema（含 V011/V012）。
        iam_service::db::ensure_schema(&pool)
            .await
            .expect("ensure iam schema on pg");
        Some(pool)
    }

    async fn pg_index_exists(pool: &DbPool, index: &str) -> bool {
        let n: i64 = idevance_common_db::db_fetch_scalar!(
            pool,
            i64,
            "SELECT COUNT(*) FROM pg_indexes WHERE indexname = ?",
            index
        )
        .expect("probe pg index");
        n > 0
    }

    async fn pg_column_exists(pool: &DbPool, column: &str) -> bool {
        let n: i64 = idevance_common_db::db_fetch_scalar!(
            pool,
            i64,
            "SELECT COUNT(*) FROM information_schema.columns \
             WHERE table_name = 'iam_bootstrap_init_requests' AND column_name = ?",
            column
        )
        .expect("probe pg column");
        n > 0
    }

    #[tokio::test]
    async fn pg_v011_recovers_when_table_exists_but_index_missing() {
        let Some(pool) = fresh_pg_db().await else {
            return;
        };
        db_execute!(pool, "DROP INDEX idx_iam_bootstrap_init_requests_status")
            .expect("drop v011 index");
        db_execute!(pool, "DROP TABLE IF EXISTS iam_migration_v011_applied")
            .expect("drop v011 sentinel");
        db_execute!(
            pool,
            "INSERT INTO iam_bootstrap_init_requests (status, started_at, updated_at) \
             VALUES ('running', NOW(), NOW())"
        )
        .expect("seed one row");

        iam_service::db::ensure_schema(&pool)
            .await
            .expect("ensure_schema must recover V011");

        assert!(
            pg_index_exists(&pool, "idx_iam_bootstrap_init_requests_status").await,
            "V011 index must be recreated"
        );
        let (n,): (i64,) = idevance_common_db::db_fetch_one!(
            pool,
            (i64,),
            "SELECT COUNT(*) FROM iam_bootstrap_init_requests"
        )
        .expect("count rows");
        assert_eq!(n, 1, "existing data must survive recovery");
    }

    #[tokio::test]
    async fn pg_v012_recovers_when_index_or_column_missing() {
        let Some(pool) = fresh_pg_db().await else {
            return;
        };

        // 现场一：仅索引缺失。
        db_execute!(pool, "DROP INDEX uk_iam_bootstrap_admin_user").expect("drop unique index");
        db_execute!(pool, "DROP TABLE IF EXISTS iam_migration_v012_applied")
            .expect("drop v012 sentinel");
        iam_service::db::ensure_schema(&pool)
            .await
            .expect("recover index-only missing");
        assert!(
            pg_index_exists(&pool, "uk_iam_bootstrap_admin_user").await,
            "unique index must be recreated"
        );

        // 现场二：列与索引都缺失。
        db_execute!(pool, "DROP INDEX uk_iam_bootstrap_admin_user").expect("drop unique index");
        db_execute!(
            pool,
            "ALTER TABLE iam_bootstrap_init_requests DROP COLUMN admin_user_id"
        )
        .expect("drop column");
        db_execute!(pool, "DROP TABLE IF EXISTS iam_migration_v012_applied")
            .expect("drop v012 sentinel");
        iam_service::db::ensure_schema(&pool)
            .await
            .expect("recover column + index");
        assert!(
            pg_column_exists(&pool, "admin_user_id").await,
            "column must be re-added"
        );
        assert!(
            pg_index_exists(&pool, "uk_iam_bootstrap_admin_user").await,
            "unique index must be recreated"
        );
    }
}
