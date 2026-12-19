use crate::db::DbPool;
use crate::store::{TokenStore, TokenStoreError};
use async_trait::async_trait;
use idevance_common_db::{db_execute, db_fetch_optional, db_fetch_scalar};

/// SQL-backed `TokenStore` implementation (MySQL / PostgreSQL via `DbPool`).
///
/// Preserves the exact SQL statements, duplicate-key idempotency, and atomic
/// `UPDATE ... WHERE consumed_at IS NULL AND expires_at > NOW()` semantics of
/// the original `service/*_svc` functions.
#[derive(Clone)]
pub struct SqlTokenStore {
    pool: DbPool,
}

impl SqlTokenStore {
    pub fn new(pool: DbPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &DbPool {
        &self.pool
    }
}

#[async_trait]
impl TokenStore for SqlTokenStore {
    async fn revoke_jti(&self, jti: &str, ttl_sec: i64) -> Result<(), TokenStoreError> {
        let expires_at = chrono::Utc::now() + chrono::Duration::seconds(ttl_sec);
        let res = db_execute!(
            &self.pool,
            "INSERT INTO token_revoked_jtis (jti, expires_at) VALUES (?, ?)",
            jti,
            expires_at
        );
        match res {
            Ok(_) => Ok(()),
            Err(ref e) if crate::db::is_duplicate_key(e) => Ok(()),
            Err(e) => Err(TokenStoreError::Database(e)),
        }
    }

    async fn is_jti_revoked(&self, jti: &str) -> Result<bool, TokenStoreError> {
        // Use COUNT(*) instead of `SELECT 1` so both MySQL and PostgreSQL decode to i64.
        let n: i64 = db_fetch_scalar!(
            &self.pool,
            i64,
            "SELECT COUNT(*) FROM token_revoked_jtis WHERE jti = ? AND expires_at > NOW()",
            jti
        )?;
        Ok(n > 0)
    }

    async fn mark_refresh_jti(&self, jti: &str, ttl_sec: i64) -> Result<(), TokenStoreError> {
        let _ = self.try_mark_refresh_jti(jti, ttl_sec).await?;
        Ok(())
    }

    async fn try_mark_refresh_jti(&self, jti: &str, ttl_sec: i64) -> Result<bool, TokenStoreError> {
        let expires_at = chrono::Utc::now() + chrono::Duration::seconds(ttl_sec);
        let res = db_execute!(
            &self.pool,
            "INSERT INTO token_refresh_markers (jti, expires_at) VALUES (?, ?)",
            jti,
            expires_at
        );
        match res {
            Ok(_) => Ok(true),
            Err(ref e) if crate::db::is_duplicate_key(e) => Ok(false),
            Err(e) => Err(TokenStoreError::Database(e)),
        }
    }

    async fn is_refresh_jti_marked(&self, jti: &str) -> Result<bool, TokenStoreError> {
        // Use COUNT(*) instead of `SELECT 1` so both MySQL and PostgreSQL decode to i64.
        let n: i64 = db_fetch_scalar!(
            &self.pool,
            i64,
            "SELECT COUNT(*) FROM token_refresh_markers WHERE jti = ? AND expires_at > NOW()",
            jti
        )?;
        Ok(n > 0)
    }

    async fn save_auth_code(
        &self,
        code: &str,
        user_id: &str,
        ttl_sec: i64,
    ) -> Result<(), TokenStoreError> {
        let expires_at = chrono::Utc::now() + chrono::Duration::seconds(ttl_sec);
        let res = db_execute!(
            &self.pool,
            "INSERT INTO token_auth_codes (code, user_id, expires_at) VALUES (?, ?, ?)",
            code,
            user_id,
            expires_at
        );
        match res {
            Ok(_) => Ok(()),
            // Duplicate PK is treated as an idempotent no-op (MySQL 23000 / PG 23505).
            Err(ref e) if crate::db::is_duplicate_key(e) => Ok(()),
            Err(e) => Err(TokenStoreError::Database(e)),
        }
    }

    async fn consume_auth_code(&self, code: &str) -> Result<Option<String>, TokenStoreError> {
        let affected = db_execute!(
            &self.pool,
            "UPDATE token_auth_codes SET consumed_at = NOW() \
             WHERE code = ? AND consumed_at IS NULL AND expires_at > NOW()",
            code
        )?;
        if affected == 0 {
            return Ok(None);
        }
        let row: Option<(String,)> = db_fetch_optional!(
            &self.pool,
            (String,),
            "SELECT user_id FROM token_auth_codes WHERE code = ?",
            code
        )?;
        Ok(row.map(|(u,)| u))
    }
}
