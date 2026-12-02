use crate::db::DbPool;
use crate::store::{SqlTokenStore, TokenStore, TokenStoreError};

/// Mark a refresh JTI via any `TokenStore` implementation (idempotent on duplicates).
pub async fn mark_with_store<S: TokenStore + ?Sized>(
    store: &S,
    jti: &str,
    ttl_sec: i64,
) -> Result<(), TokenStoreError> {
    store.mark_refresh_jti(jti, ttl_sec).await
}

/// Atomically mark a refresh JTI on first use.
/// Returns `Ok(true)` if newly claimed, `Ok(false)` if already used (replay).
pub async fn try_mark_with_store<S: TokenStore + ?Sized>(
    store: &S,
    jti: &str,
    ttl_sec: i64,
) -> Result<bool, TokenStoreError> {
    store.try_mark_refresh_jti(jti, ttl_sec).await
}

/// Check whether a refresh JTI is marked via any `TokenStore` implementation.
pub async fn is_marked_with_store<S: TokenStore + ?Sized>(
    store: &S,
    jti: &str,
) -> Result<bool, TokenStoreError> {
    store.is_refresh_jti_marked(jti).await
}

/// 记录一个 refresh jti（幂等：重复 jti 视为已记录）。
///
/// 跨方言语义：MySQL 原来是 `INSERT IGNORE`，PG 没有等价语法，
/// 故统一写裸 `INSERT` 并把「重复键」错误视为成功（见 `db::is_duplicate_key`）。
pub async fn mark(pool: &DbPool, jti: &str, ttl_sec: i64) -> Result<(), sqlx::Error> {
    let store = SqlTokenStore::new(pool.clone());
    mark_with_store(&store, jti, ttl_sec)
        .await
        .map_err(TokenStoreError::into_sqlx_error)
}

pub async fn is_marked(pool: &DbPool, jti: &str) -> Result<bool, sqlx::Error> {
    let store = SqlTokenStore::new(pool.clone());
    is_marked_with_store(&store, jti)
        .await
        .map_err(TokenStoreError::into_sqlx_error)
}
