use crate::store::{MenuConfigRow, MenuConfigStore, MenuConfigStoreError, NewMenuConfig};
use async_trait::async_trait;
use digua_common_db::dialect::DialectKind;
use digua_common_db::{db_execute, db_fetch_all, db_fetch_optional, db_fetch_scalar, DbPool};

/// json 列取成字符串的方言表达式。
///
/// - MySQL：`JSON` 列不能直接解到 `String`，必须 `CAST(... AS CHAR)`；
/// - PostgreSQL：json 类型（OID `json`）sqlx 没有 `String` 的解码实现，
///   且 `sqlx::query_as` 不做隐式转换，必须显式 `::text`；
/// - SQLite：json 存的就是 TEXT，原样取。
///
/// （自 `service/menu_config_svc.rs` 逐字迁入，WP-1C-S4。）
fn routes_json_text_expr(dialect: DialectKind) -> &'static str {
    match dialect {
        DialectKind::Postgres => "routes_json::text",
        DialectKind::Mysql => "CAST(routes_json AS CHAR)",
        _ => "routes_json",
    }
}

/// `MenuConfigRow` 的 SELECT 字段列表（唯一的字段来源，避免三份重复）。
fn select_fields(dialect: DialectKind) -> String {
    format!(
        "id, version, name, description, {} AS routes_json, routes_etag, status, is_active, \
         created_by, created_at, updated_at, published_at",
        routes_json_text_expr(dialect)
    )
}

/// 「当前时间」的方言表达式。
///
/// MySQL 沿用历史的 `NOW()`（本地时区，与既有 `TIMESTAMP` 列一致，不做行为变更）；
/// PostgreSQL 用 `now()`（`TIMESTAMPTZ`，会话时区已由 `init_pool_with` 锁 UTC）；
/// SQLite 用 `CURRENT_TIMESTAMP`。
fn now_expr(dialect: DialectKind) -> &'static str {
    match dialect {
        DialectKind::Postgres => "now()",
        DialectKind::Sqlite => "CURRENT_TIMESTAMP",
        _ => "NOW()",
    }
}

/// 写入 json 列时占位符后面的强转后缀。
///
/// PostgreSQL 的 `json` 列**不接受 TEXT 参数**：sqlx 以 TEXT 类型 OID 发送 `String`，
/// 而 `text → json` 在 pg_cast 里没有 assignment 转换，服务端直接报
/// `42804 column "routes_json" is of type json but expression is of type text`，
/// 必须显式 `$n::json`。MySQL 的 `JSON` 列接受字符串、SQLite 的 json 就是 TEXT，
/// 两者都不需要强转。
fn json_param_cast(dialect: DialectKind) -> &'static str {
    match dialect {
        DialectKind::Postgres => "::json",
        _ => "",
    }
}

/// SQL-backed `MenuConfigStore` (MySQL / PostgreSQL / SQLite via `DbPool`).
/// SQL 逐字迁自 `service/menu_config_svc.rs`（WP-1C-S4），含 publish 的三方言
/// 事务分支（survey 04 §1.4 白名单语义原样保留）。
#[derive(Clone)]
pub struct SqlMenuConfigStore {
    pool: DbPool,
}

impl SqlMenuConfigStore {
    pub fn new(pool: DbPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &DbPool {
        &self.pool
    }
}

#[async_trait]
impl MenuConfigStore for SqlMenuConfigStore {
    async fn list(&self) -> Result<Vec<MenuConfigRow>, MenuConfigStoreError> {
        let sql = format!(
            "SELECT {} FROM prue_menu_configs WHERE deleted_at IS NULL ORDER BY version DESC",
            select_fields(self.pool.dialect())
        );
        let rows: Vec<MenuConfigRow> = db_fetch_all!(&self.pool, MenuConfigRow, sql)?;
        Ok(rows)
    }

    async fn get(&self, id: &str) -> Result<Option<MenuConfigRow>, MenuConfigStoreError> {
        let sql = format!(
            "SELECT {} FROM prue_menu_configs WHERE id = ? AND deleted_at IS NULL",
            select_fields(self.pool.dialect())
        );
        let row: Option<MenuConfigRow> = db_fetch_optional!(&self.pool, MenuConfigRow, sql, id)?;
        Ok(row)
    }

    async fn insert_draft(&self, n: &NewMenuConfig) -> Result<(), MenuConfigStoreError> {
        let dialect = self.pool.dialect();
        let sql = format!(
            "INSERT INTO prue_menu_configs \
             (id, version, name, description, routes_json, routes_etag, status, is_active, \
              created_by, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?{json_cast}, ?, 'draft', ?, ?, {now}, {now})",
            json_cast = json_param_cast(dialect),
            now = now_expr(dialect)
        );
        db_execute!(
            &self.pool,
            sql,
            &n.id,
            n.version,
            &n.name,
            &n.description,
            &n.routes_json,
            &n.routes_etag,
            false,
            &n.created_by
        )?;
        Ok(())
    }

    async fn update_draft(
        &self,
        id: &str,
        name: String,
        description: Option<String>,
        routes_json: String,
        new_etag: String,
        expected_etag: &str,
    ) -> Result<bool, MenuConfigStoreError> {
        let dialect = self.pool.dialect();
        let sql = format!(
            "UPDATE prue_menu_configs SET name = ?, description = ?, routes_json = ?{json_cast}, \
             routes_etag = ?, updated_at = {now} \
             WHERE id = ? AND deleted_at IS NULL AND routes_etag = ?",
            json_cast = json_param_cast(dialect),
            now = now_expr(dialect)
        );
        let affected = db_execute!(
            &self.pool,
            sql,
            &name,
            &description,
            &routes_json,
            &new_etag,
            id,
            expected_etag
        )?;
        Ok(affected > 0)
    }

    async fn publish(&self, id: &str) -> Result<(), MenuConfigStoreError> {
        // ⚠️ 此处是**唯一保留**的 `DbPool` match，原因是基座层没有跨方言事务抽象：
        // `sqlx::Transaction<'_, DB>` 的 `DB` 是具体类型（MySql / Postgres / Sqlite），
        // 无法用同一个值承载三种后端，因此 `begin()` 必须按后端分别取。
        // 「全量置 false」+「激活目标」两条语句必须原子生效（否则并发发布会短暂没有激活项），
        // 所以不能简单拆成两次 `db_execute!` 而丢掉事务。
        // MySQL 与 PostgreSQL 的 SQL 文本只差 `NOW()` / `now()` 与占位符写法。
        // （survey 04 §1.4 白名单：本事务语义原样保留，WP-1C-S4 仅做位置迁移。）
        match &self.pool {
            DbPool::Mysql(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query(
                    "UPDATE prue_menu_configs SET is_active = false WHERE deleted_at IS NULL",
                )
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE prue_menu_configs SET status = 'published', is_active = true, \
                     published_at = NOW(), updated_at = NOW() \
                     WHERE id = ? AND deleted_at IS NULL",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
            }
            // 该臂随 feature 存在性裁剪：未开 `postgres` 时 `DbPool` 没有 Postgres 变体。
            #[cfg(feature = "postgres")]
            DbPool::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query(
                    "UPDATE prue_menu_configs SET is_active = false WHERE deleted_at IS NULL",
                )
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE prue_menu_configs SET status = 'published', is_active = true, \
                     published_at = now(), updated_at = now() \
                     WHERE id = $1 AND deleted_at IS NULL",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
            }
            DbPool::Sqlite(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("UPDATE prue_menu_configs SET is_active = 0 WHERE deleted_at IS NULL")
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(
                    "UPDATE prue_menu_configs SET status = 'published', is_active = 1, \
                     published_at = CURRENT_TIMESTAMP, updated_at = CURRENT_TIMESTAMP \
                     WHERE id = ? AND deleted_at IS NULL",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
            }
        }
        Ok(())
    }

    async fn soft_delete(&self, id: &str) -> Result<bool, MenuConfigStoreError> {
        let now = now_expr(self.pool.dialect());
        let sql = format!(
            "UPDATE prue_menu_configs SET deleted_at = {now}, updated_at = {now} \
             WHERE id = ? AND deleted_at IS NULL"
        );
        let rows_affected = db_execute!(&self.pool, sql, id)?;
        Ok(rows_affected > 0)
    }

    async fn active_routes(&self) -> Result<Option<String>, MenuConfigStoreError> {
        // 只选一个字段，因此不复用 `select_fields`，但复用 json→text 表达式。
        let sql = format!(
            "SELECT {} AS routes_json FROM prue_menu_configs \
             WHERE is_active = TRUE AND deleted_at IS NULL ORDER BY version DESC LIMIT 1",
            routes_json_text_expr(self.pool.dialect())
        );
        let row: Option<(String,)> = db_fetch_optional!(&self.pool, (String,), sql)?;
        Ok(row.map(|(r,)| r))
    }

    async fn max_version(&self) -> Result<i64, MenuConfigStoreError> {
        // Includes soft-deleted rows: version never reuses a number, otherwise
        // rewind-after-delete collides with UNIQUE(version).
        // 三方言同一份 SQL：`COALESCE(MAX(version), 0)`。
        let sql = "SELECT COALESCE(MAX(version), 0) FROM prue_menu_configs";
        let current: i64 = db_fetch_scalar!(&self.pool, i64, sql)?;
        Ok(current)
    }
}
