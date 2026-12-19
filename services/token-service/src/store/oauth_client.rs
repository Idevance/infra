use crate::db::DbPool;
use crate::models::oauth_client::{Client, ClientRow};
use crate::store::{ClientView, OAuthClientStore, OAuthClientStoreError};
use async_trait::async_trait;
use idevance_common_db::{
    db_execute, db_fetch_optional, db_fetch_scalar, db_qb_fetch_all, db_qb_fetch_one,
};

/// `ClientRow` 的字段清单（唯一来源，避免多份 SELECT 漂移）。
///
/// 两侧方言都直接选原列：`permissions` / `grant_types` 由 sqlx 的
/// `sqlx::types::Json<T>` 解码（PG 侧列类型是 JSONB，与 `Json<T>` 的编码类型一致；
/// MySQL 侧是 JSON）。因此**不需要** `::text` / `CAST(... AS CHAR)` 这类转换。
/// （自 `service/oauth_client_svc.rs` 逐字迁入，WP-1C-S1。）
const CLIENT_COLUMNS: &str = "client_id, client_secret_hash, name, permissions, grant_types, \
     access_token_ttl_sec, refresh_token_ttl_sec, status, user_id, expires_at, \
     created_at, updated_at";

/// SQL-backed `OAuthClientStore` implementation (MySQL / PostgreSQL via `DbPool`).
///
/// Preserves the exact SQL statements and semantics of the original
/// `service/oauth_client_svc` functions: bare INSERT (duplicate PK surfaces as
/// an error), explicit `updated_at` writes (avoiding reliance on MySQL's
/// column-level `ON UPDATE CURRENT_TIMESTAMP`), QueryBuilder LIKE listing with
/// `created_at DESC` ordering, and affected-row-based booleans.
#[derive(Clone)]
pub struct SqlOAuthClientStore {
    pool: DbPool,
}

impl SqlOAuthClientStore {
    pub fn new(pool: DbPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &DbPool {
        &self.pool
    }
}

#[async_trait]
impl OAuthClientStore for SqlOAuthClientStore {
    async fn find(&self, client_id: &str) -> Result<Option<Client>, OAuthClientStoreError> {
        let sql = format!("SELECT {CLIENT_COLUMNS} FROM token_oauth_clients WHERE client_id = ?");
        let row: Option<ClientRow> = db_fetch_optional!(&self.pool, ClientRow, sql, client_id)?;
        Ok(row.map(|r| r.into_dto()))
    }

    async fn insert(&self, c: &Client) -> Result<(), OAuthClientStoreError> {
        let perms = sqlx::types::Json(&c.permissions);
        let grants = sqlx::types::Json(&c.grant_types);
        db_execute!(
            &self.pool,
            "INSERT INTO token_oauth_clients \
             (client_id, client_secret_hash, name, permissions, grant_types, \
              access_token_ttl_sec, refresh_token_ttl_sec, status, user_id, expires_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &c.client_id,
            &c.client_secret_hash,
            &c.name,
            perms,
            grants,
            c.access_token_ttl_sec,
            c.refresh_token_ttl_sec,
            &c.status,
            &c.user_id,
            &c.expires_at
        )?;
        Ok(())
    }

    async fn count(&self) -> Result<i64, OAuthClientStoreError> {
        let n: i64 = db_fetch_scalar!(&self.pool, i64, "SELECT COUNT(*) FROM token_oauth_clients")?;
        Ok(n)
    }

    async fn list(
        &self,
        keyword: Option<&str>,
        status: Option<&str>,
        page: u32,
        size: u32,
    ) -> Result<(Vec<ClientView>, i64), OAuthClientStoreError> {
        let page = page.max(1);
        let size = size.clamp(1, 200);
        // `size` / `offset` 必须是 i64：sqlx-postgres 没有 u32 的 Encode 实现。
        let offset: i64 = ((page - 1) as i64) * (size as i64);
        let kw_pat = keyword
            .map(|k| format!("%{}%", k))
            .unwrap_or_else(|| "%".into());
        let st = status.map(|s| s.to_string());

        let rows: Vec<ClientRow> = db_qb_fetch_all!(&self.pool, ClientRow, |qb| {
            qb.push("SELECT ")
                .push(CLIENT_COLUMNS)
                .push(" FROM token_oauth_clients WHERE 1=1");
            if st.is_some() {
                qb.push(" AND status = ").push_bind(st.as_ref());
            }
            qb.push(" AND (client_id LIKE ")
                .push_bind(&kw_pat)
                .push(" OR name LIKE ")
                .push_bind(&kw_pat)
                .push(")");
            qb.push(" ORDER BY created_at DESC LIMIT ")
                .push_bind(size as i64);
            qb.push(" OFFSET ").push_bind(offset);
        })?;

        let total: (i64,) = db_qb_fetch_one!(&self.pool, (i64,), |qb| {
            qb.push("SELECT COUNT(*) FROM token_oauth_clients WHERE 1=1");
            if st.is_some() {
                qb.push(" AND status = ").push_bind(st.as_ref());
            }
            qb.push(" AND (client_id LIKE ")
                .push_bind(&kw_pat)
                .push(" OR name LIKE ")
                .push_bind(&kw_pat)
                .push(")");
        })?;

        Ok((rows.into_iter().map(ClientView::from).collect(), total.0))
    }

    async fn update_fields(
        &self,
        client_id: &str,
        name: String,
        permissions: Vec<String>,
        grant_types: Vec<String>,
        access_token_ttl_sec: i64,
        refresh_token_ttl_sec: i64,
        status: String,
    ) -> Result<bool, OAuthClientStoreError> {
        let perms = sqlx::types::Json(&permissions);
        let grants = sqlx::types::Json(&grant_types);
        // ⚠️ `updated_at` 由应用层显式写：MySQL 侧过去靠列级
        // `ON UPDATE CURRENT_TIMESTAMP` 自动刷新，PG 无该语法，故两侧统一成显式赋值
        // （MySQL 也接受显式值并覆盖自动刷新，行为一致）。
        let affected = db_execute!(
            &self.pool,
            "UPDATE token_oauth_clients SET name = ?, permissions = ?, grant_types = ?, \
             access_token_ttl_sec = ?, refresh_token_ttl_sec = ?, status = ?, updated_at = ? \
             WHERE client_id = ?",
            &name,
            perms,
            grants,
            access_token_ttl_sec,
            refresh_token_ttl_sec,
            &status,
            chrono::Utc::now(),
            client_id
        )?;
        Ok(affected > 0)
    }

    async fn update_secret_hash(
        &self,
        client_id: &str,
        secret_hash: &str,
    ) -> Result<bool, OAuthClientStoreError> {
        // 同 `update_fields`：`updated_at` 显式维护（PG 无列级 ON UPDATE）。
        let affected = db_execute!(
            &self.pool,
            "UPDATE token_oauth_clients SET client_secret_hash = ?, updated_at = ? \
             WHERE client_id = ?",
            secret_hash,
            chrono::Utc::now(),
            client_id
        )?;
        Ok(affected > 0)
    }

    async fn delete(&self, client_id: &str) -> Result<bool, OAuthClientStoreError> {
        let affected = db_execute!(
            &self.pool,
            "DELETE FROM token_oauth_clients WHERE client_id = ?",
            client_id
        )?;
        Ok(affected > 0)
    }
}
