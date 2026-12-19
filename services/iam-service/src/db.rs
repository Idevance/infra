//! iam-service 的方言无关 DB 层（MySQL / PostgreSQL）。
//!
//! 迁移脚本按方言选择（`migrations/mysql/` vs `migrations/postgres/`），
//! marker 探测统一走 `idevance_common_db::migration_state::probe_marker`
//! （内部对 PG 用 `current_schema()`、MySQL 用 `DATABASE()`）。
//!
//! 与 `notification-service/src/db.rs` / `config-service/src/db.rs` 保持同一套结构：
//! 双方言 `include_str!` + `script_for` 方言选择 + `apply_script` 剥注释逐条执行。
//!
//! ⚠️ 执行器是「先按 ASCII 分号切分、再剥离 `--` 注释行」，
//! 因此**迁移文件的注释里不能出现 ASCII 分号**。

use crate::config::DatabaseConfig;
use idevance_common_db::dialect::DialectKind;
use idevance_common_db::{db_execute, migration_state, DbPool};
use tracing::{info, warn};

const V001_SQL_MYSQL: &str = include_str!("../migrations/mysql/V001__init.sql");
const V001_SQL_POSTGRES: &str = include_str!("../migrations/postgres/V001__init.sql");
const V002_SQL_MYSQL: &str = include_str!("../migrations/mysql/V002__outbox_archive.sql");
const V002_SQL_POSTGRES: &str = include_str!("../migrations/postgres/V002__outbox_archive.sql");
const V003_SQL_MYSQL: &str = include_str!("../migrations/mysql/V003__tenants.sql");
const V003_SQL_POSTGRES: &str = include_str!("../migrations/postgres/V003__tenants.sql");
const V004_SQL_MYSQL: &str = include_str!("../migrations/mysql/V004__tenant_business_tables.sql");
const V004_SQL_POSTGRES: &str =
    include_str!("../migrations/postgres/V004__tenant_business_tables.sql");
const V005_SQL_MYSQL: &str = include_str!("../migrations/mysql/V005__platform_admin_role.sql");
const V005_SQL_POSTGRES: &str =
    include_str!("../migrations/postgres/V005__platform_admin_role.sql");
const V006_SQL_MYSQL: &str = include_str!("../migrations/mysql/V006__org_unit_path.sql");
const V006_SQL_POSTGRES: &str = include_str!("../migrations/postgres/V006__org_unit_path.sql");
const V007_SQL_MYSQL: &str = include_str!("../migrations/mysql/V007__system_menu_permission.sql");
const V007_SQL_POSTGRES: &str =
    include_str!("../migrations/postgres/V007__system_menu_permission.sql");
const V008_SQL_MYSQL: &str =
    include_str!("../migrations/mysql/V008__rebind_tenant_admin_permissions.sql");
const V008_SQL_POSTGRES: &str =
    include_str!("../migrations/postgres/V008__rebind_tenant_admin_permissions.sql");
const V009_SQL_MYSQL: &str = include_str!("../migrations/mysql/V009__align_bigint_signed.sql");
const V009_SQL_POSTGRES: &str =
    include_str!("../migrations/postgres/V009__align_bigint_signed.sql");
const V010_SQL_MYSQL: &str = include_str!("../migrations/mysql/V010__iam_self_service.sql");
const V010_SQL_POSTGRES: &str = include_str!("../migrations/postgres/V010__iam_self_service.sql");
const V011_SQL_MYSQL: &str = include_str!("../migrations/mysql/V011__bootstrap.sql");
const V011_SQL_POSTGRES: &str = include_str!("../migrations/postgres/V011__bootstrap.sql");
const V012_SQL_MYSQL: &str = include_str!("../migrations/mysql/V012__bootstrap_admin_claim.sql");
const V012_SQL_POSTGRES: &str =
    include_str!("../migrations/postgres/V012__bootstrap_admin_claim.sql");
const V013_SQL_MYSQL: &str =
    include_str!("../migrations/mysql/V013__seed_contract_permissions.sql");
const V013_SQL_POSTGRES: &str =
    include_str!("../migrations/postgres/V013__seed_contract_permissions.sql");

/// V001 的 marker 表：它创建的第一张业务表（与 `migration_state` 端点自描述一致）。
const SCHEMA_MARKER_TABLE: &str = "iam_users";
/// V002 的 marker 表：归档表本身（V002 只建这一张表）。
const V002_MARKER_TABLE: &str = "iam_outbox_events_archive";
/// V003 的 marker 表：租户表本身。
const V003_MARKER_TABLE: &str = "iam_tenants";
/// V004~V008 是 ALTER / 种子修正型迁移，无天然业务表可探测，
/// 由 `ensure_schema` 在脚本执行后建同名哨兵表（与 MySQL 侧既有约定一致）。
const V004_MARKER_TABLE: &str = "iam_migration_v004_applied";
const V005_MARKER_TABLE: &str = "iam_migration_v005_applied";
const V006_MARKER_TABLE: &str = "iam_migration_v006_applied";
const V007_MARKER_TABLE: &str = "iam_migration_v007_applied";
const V008_MARKER_TABLE: &str = "iam_migration_v008_applied";
/// V009：MySQL 侧把 iam_tenants.id 与四张表的 tenant_id 改有符号 BIGINT
/// （sqlx i64 解码要求，notification V004 同款）；PG 侧空操作。
const V009_MARKER_TABLE: &str = "iam_migration_v009_applied";
/// V010: self-service one-time tokens (password reset + invitation).
const V010_MARKER_TABLE: &str = "iam_migration_v010_applied";
/// V011: bootstrap init requests。ALTER/组合型迁移与 V004~V010 同约定走
/// 独立哨兵表——V011 含「建表 + 建索引」两条 DDL，若沿用 init requests
/// 表本身当 marker，表建成功而索引失败时下一次启动会整段跳过 V011，
/// 索引永久缺失。哨兵由 `apply_v011` 在全部结构就绪后写入。
const V011_MARKER_TABLE: &str = "iam_migration_v011_applied";
/// V012: bootstrap admin claim 列（ALTER 型，哨兵表探测）。
const V012_MARKER_TABLE: &str = "iam_migration_v012_applied";
/// V013: 播种全部 57 个平台契约权限码并分别绑定 platform_admin / tenant_admin（WP-IAM-SECURITY-01 FIX-D + 方案 A 业务解耦）。
const V013_MARKER_TABLE: &str = "iam_migration_v013_applied";

pub async fn connect(config: &DatabaseConfig) -> anyhow::Result<DbPool> {
    // 按URL判方言建池（PG 分支由 `init_pool_with` 锁定会话时区为 UTC）。
    let pool = idevance_common_db::init_pool_with(&config.url, config.max_connections).await?;
    ensure_schema(&pool).await?;
    Ok(pool)
}

pub async fn ensure_schema(pool: &DbPool) -> anyhow::Result<()> {
    let dialect = pool.dialect();

    if !table_exists(pool, SCHEMA_MARKER_TABLE).await? {
        info!(marker = SCHEMA_MARKER_TABLE, dialect = ?dialect, "iam schema missing, applying V001");
        apply_script(
            pool,
            script_for(dialect, V001_SQL_MYSQL, V001_SQL_POSTGRES),
            "V001",
        )
        .await?;
        info!("iam initial migration applied");
    } else {
        info!(
            marker = SCHEMA_MARKER_TABLE,
            "iam schema present, skip V001"
        );
    }

    if !table_exists(pool, V002_MARKER_TABLE).await? {
        info!(marker = V002_MARKER_TABLE, "applying V002");
        apply_script(
            pool,
            script_for(dialect, V002_SQL_MYSQL, V002_SQL_POSTGRES),
            "V002",
        )
        .await?;
        info!("iam V002 (outbox archive) applied");
    } else {
        info!(marker = V002_MARKER_TABLE, "iam V002 already applied, skip");
    }

    if !table_exists(pool, V003_MARKER_TABLE).await? {
        info!(marker = V003_MARKER_TABLE, "applying V003");
        apply_script(
            pool,
            script_for(dialect, V003_SQL_MYSQL, V003_SQL_POSTGRES),
            "V003",
        )
        .await?;
        info!("iam V003 (tenants) applied");
    } else {
        info!(marker = V003_MARKER_TABLE, "iam V003 already applied, skip");
    }

    apply_with_sentinel(
        pool,
        dialect,
        V004_MARKER_TABLE,
        "V004",
        "tenant business tables",
        V004_SQL_MYSQL,
        V004_SQL_POSTGRES,
    )
    .await?;
    apply_with_sentinel(
        pool,
        dialect,
        V005_MARKER_TABLE,
        "V005",
        "platform_admin role",
        V005_SQL_MYSQL,
        V005_SQL_POSTGRES,
    )
    .await?;
    apply_with_sentinel(
        pool,
        dialect,
        V006_MARKER_TABLE,
        "V006",
        "org unit path",
        V006_SQL_MYSQL,
        V006_SQL_POSTGRES,
    )
    .await?;
    apply_with_sentinel(
        pool,
        dialect,
        V007_MARKER_TABLE,
        "V007",
        "system menu permission",
        V007_SQL_MYSQL,
        V007_SQL_POSTGRES,
    )
    .await?;
    apply_with_sentinel(
        pool,
        dialect,
        V008_MARKER_TABLE,
        "V008",
        "rebind tenant_admin permissions",
        V008_SQL_MYSQL,
        V008_SQL_POSTGRES,
    )
    .await?;
    apply_with_sentinel(
        pool,
        dialect,
        V009_MARKER_TABLE,
        "V009",
        "align bigint signed",
        V009_SQL_MYSQL,
        V009_SQL_POSTGRES,
    )
    .await?;
    apply_with_sentinel(
        pool,
        dialect,
        V010_MARKER_TABLE,
        "V010",
        "self service one time tokens",
        V010_SQL_MYSQL,
        V010_SQL_POSTGRES,
    )
    .await?;
    apply_v011(pool, dialect).await?;
    apply_v012(pool, dialect).await?;
    apply_with_sentinel(
        pool,
        dialect,
        V013_MARKER_TABLE,
        "V013",
        "seed 57 platform contract permissions",
        V013_SQL_MYSQL,
        V013_SQL_POSTGRES,
    )
    .await?;

    Ok(())
}

/// V011（bootstrap init requests）的部分执行恢复。
///
/// 脚本 = `CREATE TABLE IF NOT EXISTS`（幂等，直接执行）+ `CREATE INDEX`
///（MySQL 8.0 无 `CREATE INDEX IF NOT EXISTS`，PG 的 `IF NOT EXISTS` 也不
/// 能替代「marker 已存在则整段跳过」的语义）——索引按数据字典探测，
/// 缺失才执行；全部结构就绪后才建哨兵表确认完成。表已存在而索引缺失
/// （上一次执行中途失败）时重跑补齐，既有数据不受影响。
async fn apply_v011(pool: &DbPool, dialect: DialectKind) -> anyhow::Result<()> {
    if table_exists(pool, V011_MARKER_TABLE).await? {
        info!(marker = V011_MARKER_TABLE, "iam V011 already applied, skip");
        return Ok(());
    }
    info!(marker = V011_MARKER_TABLE, "applying V011");
    let script = script_for(dialect, V011_SQL_MYSQL, V011_SQL_POSTGRES);
    for stmt in &split_statements(script) {
        if is_create_index(stmt) {
            if !index_exists(
                pool,
                "iam_bootstrap_init_requests",
                "idx_iam_bootstrap_init_requests_status",
            )
            .await?
            {
                db_execute!(pool, stmt)?;
            }
        } else {
            // CREATE TABLE IF NOT EXISTS（业务表与哨兵表）：幂等，直接执行。
            db_execute!(pool, stmt)?;
        }
    }
    info!("iam V011 (bootstrap init requests) applied");
    Ok(())
}

/// V012（bootstrap admin claim）的部分执行恢复。
///
/// 脚本 = `ALTER TABLE ADD COLUMN` + `CREATE UNIQUE INDEX` + 哨兵表。ADD
/// COLUMN 双方言都不可重入（MySQL 8.0 无 `IF NOT EXISTS`），唯一索引同理
/// ——列与索引各自按数据字典探测，缺哪个补哪个；全部结构正确后才写
/// 哨兵确认完成。仅凭某一列存在不再视整个迁移完成。
async fn apply_v012(pool: &DbPool, dialect: DialectKind) -> anyhow::Result<()> {
    if table_exists(pool, V012_MARKER_TABLE).await? {
        info!(marker = V012_MARKER_TABLE, "iam V012 already applied, skip");
        return Ok(());
    }
    info!(marker = V012_MARKER_TABLE, "applying V012");
    let script = script_for(dialect, V012_SQL_MYSQL, V012_SQL_POSTGRES);
    for stmt in &split_statements(script) {
        if is_create_index(stmt) {
            if !index_exists(
                pool,
                "iam_bootstrap_init_requests",
                "uk_iam_bootstrap_admin_user",
            )
            .await?
            {
                db_execute!(pool, stmt)?;
            }
        } else if is_alter_table(stmt) {
            if !column_exists(pool, "iam_bootstrap_init_requests", "admin_user_id").await? {
                db_execute!(pool, stmt)?;
            }
        } else {
            // 哨兵表 CREATE TABLE IF NOT EXISTS：幂等，直接执行。
            db_execute!(pool, stmt)?;
        }
    }
    info!("iam V012 (bootstrap admin claim) applied");
    Ok(())
}

/// 与 [`apply_script`] 同口径的语句切分（剥 `--` 注释行 + 按分号切分）。
fn split_statements(script: &str) -> Vec<String> {
    script
        .split(';')
        .map(|stmt| {
            stmt.lines()
                .filter(|l| !l.trim_start().starts_with("--"))
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

fn is_create_index(stmt: &str) -> bool {
    stmt.to_ascii_uppercase().starts_with("CREATE UNIQUE INDEX")
        || stmt.to_ascii_uppercase().starts_with("CREATE INDEX")
}

fn is_alter_table(stmt: &str) -> bool {
    stmt.to_ascii_uppercase().starts_with("ALTER TABLE")
}

/// 列存在性探测（双方言数据字典）：MySQL `information_schema.COLUMNS` +
/// `DATABASE()`；PG `information_schema.columns` + `current_schema()`。
/// 数据字典函数双方言不同，`db_*!` 宏的单 SQL 模型不适用，直接分支写。
async fn column_exists(pool: &DbPool, table: &str, column: &str) -> anyhow::Result<bool> {
    let n: i64 = match pool {
        #[cfg(feature = "mysql")]
        DbPool::Mysql(p) => {
            sqlx::query_scalar::<sqlx::MySql, i64>(
                "SELECT COUNT(*) FROM information_schema.COLUMNS \
             WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND COLUMN_NAME = ?",
            )
            .bind(table)
            .bind(column)
            .fetch_one(p)
            .await
        }
        #[cfg(feature = "postgres")]
        DbPool::Postgres(p) => {
            sqlx::query_scalar::<sqlx::Postgres, i64>(
                "SELECT COUNT(*) FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = $1 AND column_name = $2",
            )
            .bind(table)
            .bind(column)
            .fetch_one(p)
            .await
        }
        #[allow(unreachable_patterns)]
        _ => {
            return Err(anyhow::anyhow!("column_exists: dialect not enabled"));
        }
    }
    .map_err(|e| anyhow::anyhow!("probe column {table}.{column}: {e}"))?;
    Ok(n > 0)
}

/// 索引存在性探测（双方言数据字典）：MySQL `information_schema.STATISTICS`；
/// PG `pg_indexes`。同一索引名的探测按行存在即可（多列索引会展开多行，
/// 本迁移的索引均为单列，取 COUNT > 0 语义一致）。
async fn index_exists(pool: &DbPool, table: &str, index: &str) -> anyhow::Result<bool> {
    let n: i64 = match pool {
        #[cfg(feature = "mysql")]
        DbPool::Mysql(p) => {
            sqlx::query_scalar::<sqlx::MySql, i64>(
                "SELECT COUNT(*) FROM information_schema.STATISTICS \
             WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND INDEX_NAME = ?",
            )
            .bind(table)
            .bind(index)
            .fetch_one(p)
            .await
        }
        #[cfg(feature = "postgres")]
        DbPool::Postgres(p) => {
            sqlx::query_scalar::<sqlx::Postgres, i64>(
                "SELECT COUNT(*) FROM pg_indexes \
             WHERE schemaname = current_schema() AND tablename = $1 AND indexname = $2",
            )
            .bind(table)
            .bind(index)
            .fetch_one(p)
            .await
        }
        #[allow(unreachable_patterns)]
        _ => {
            return Err(anyhow::anyhow!("index_exists: dialect not enabled"));
        }
    }
    .map_err(|e| anyhow::anyhow!("probe index {table}.{index}: {e}"))?;
    Ok(n > 0)
}

/// V004~V008 共用流程：脚本执行 + 建哨兵表（PG 侧时间列 TIMESTAMPTZ）。
#[allow(clippy::too_many_arguments)]
async fn apply_with_sentinel(
    pool: &DbPool,
    dialect: DialectKind,
    marker_table: &str,
    version: &str,
    name: &str,
    sql_mysql: &'static str,
    sql_postgres: &'static str,
) -> anyhow::Result<()> {
    if !table_exists(pool, marker_table).await? {
        info!(marker = marker_table, "applying {version}");
        apply_script(pool, script_for(dialect, sql_mysql, sql_postgres), version).await?;
        db_execute!(pool, marker_ddl(dialect, marker_table))?;
        info!("iam {version} ({name}) applied");
    } else {
        info!(marker = marker_table, "iam {version} already applied, skip");
    }
    Ok(())
}

fn script_for(dialect: DialectKind, mysql: &'static str, postgres: &'static str) -> &'static str {
    match dialect {
        DialectKind::Postgres => postgres,
        _ => mysql,
    }
}

/// 哨兵表 DDL：MySQL `DATETIME`（与既有存量库一致），PG `TIMESTAMPTZ`。
fn marker_ddl(dialect: DialectKind, table: &str) -> String {
    let ts = match dialect {
        DialectKind::Postgres => "TIMESTAMPTZ",
        _ => "DATETIME",
    };
    format!(
        "CREATE TABLE IF NOT EXISTS {table} \
         (applied_at {ts} NOT NULL DEFAULT CURRENT_TIMESTAMP)"
    )
}

async fn table_exists(pool: &DbPool, table: &str) -> anyhow::Result<bool> {
    // 统一走基座层入口：PG 用 current_schema()，MySQL 用 DATABASE()。
    migration_state::probe_marker(pool, table)
        .await
        .map_err(|e| anyhow::anyhow!("probe marker {table}: {e}"))
}

async fn apply_script(pool: &DbPool, script: &str, label: &str) -> anyhow::Result<()> {
    for stmt in script.split(';') {
        let cleaned: String = stmt
            .lines()
            .filter(|l| !l.trim_start().starts_with("--"))
            .collect::<Vec<_>>()
            .join("\n");
        let s = cleaned.trim();
        if s.is_empty() {
            continue;
        }
        let upper = s.to_ascii_uppercase();
        // MySQL 侧迁移文件头部可能有 CREATE DATABASE / USE（历史遗留），跳过。
        if upper.starts_with("CREATE DATABASE") || upper.starts_with("USE ") {
            continue;
        }
        if let Err(e) = db_execute!(pool, s) {
            warn!(statement = %first_line(s), error = %e, "iam migration statement failed");
            return Err(anyhow::anyhow!(
                "apply iam {label} ({}): {e}",
                first_line(s)
            ));
        }
    }
    Ok(())
}

fn first_line(s: &str) -> String {
    s.lines()
        .find(|l| !l.trim().is_empty() && !l.trim().starts_with("--"))
        .map(|l| l.trim().to_string())
        .unwrap_or_else(|| "<empty>".to_string())
}
