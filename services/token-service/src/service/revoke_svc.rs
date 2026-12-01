use crate::db::DbPool;
use crate::store::{SqlTokenStore, TokenStore, TokenStoreError};

/// Revoke a JTI via any `TokenStore` implementation (idempotent on duplicates).
pub async fn revoke_with_store<S: TokenStore + ?Sized>(
    store: &S,
    jti: &str,
    ttl_sec: i64,
) -> Result<(), TokenStoreError> {
    store.revoke_jti(jti, ttl_sec).await
}

/// Check whether a JTI is revoked via any `TokenStore` implementation.
pub async fn is_revoked_with_store<S: TokenStore + ?Sized>(
    store: &S,
    jti: &str,
) -> Result<bool, TokenStoreError> {
    store.is_jti_revoked(jti).await
}

/// 把一个 jti 记入吊销名单（幂等：重复吊销视为已吊销）。
///
/// 跨方言语义：MySQL 原来是 `INSERT IGNORE`，PG 没有等价语法，
/// 故统一写裸 `INSERT` 并把「重复键」错误视为成功（见 `db::is_duplicate_key`）。
pub async fn revoke(pool: &DbPool, jti: &str, ttl_sec: i64) -> Result<(), sqlx::Error> {
    let store = SqlTokenStore::new(pool.clone());
    revoke_with_store(&store, jti, ttl_sec)
        .await
        .map_err(TokenStoreError::into_sqlx_error)
}

pub async fn is_revoked(pool: &DbPool, jti: &str) -> Result<bool, sqlx::Error> {
    let store = SqlTokenStore::new(pool.clone());
    is_revoked_with_store(&store, jti)
        .await
        .map_err(TokenStoreError::into_sqlx_error)
}
