use crate::db::DbPool;
use crate::store::{SqlTokenStore, TokenStore, TokenStoreError};

/// Save an authorization code via any `TokenStore` implementation (idempotent on duplicates).
pub async fn save_with_store<S: TokenStore + ?Sized>(
    store: &S,
    code: &str,
    user_id: &str,
    ttl_sec: i64,
) -> Result<(), TokenStoreError> {
    store.save_auth_code(code, user_id, ttl_sec).await
}

/// Atomically consume an authorization code once via any `TokenStore` implementation.
pub async fn consume_with_store<S: TokenStore + ?Sized>(
    store: &S,
    code: &str,
) -> Result<Option<String>, TokenStoreError> {
    store.consume_auth_code(code).await
}

/// 写入新授权码，TTL 单位秒。重复 code 视为已存在（幂等 no-op）。
///
/// `expires_at` 由**应用侧**算出（`Utc::now() + ttl`）后绑定，
/// 不再使用 MySQL 专有的 `DATE_ADD(NOW(), INTERVAL ? SECOND)`——
/// 一条 SQL 同时适用于 MySQL / PostgreSQL。两侧会话时区都锁 UTC，
/// 因此应用时钟与数据库时钟对 `TIMESTAMP` / `TIMESTAMPTZ` 的解释一致。
pub async fn save(
    pool: &DbPool,
    code: &str,
    user_id: &str,
    ttl_sec: i64,
) -> Result<(), sqlx::Error> {
    let store = SqlTokenStore::new(pool.clone());
    save_with_store(&store, code, user_id, ttl_sec)
        .await
        .map_err(TokenStoreError::into_sqlx_error)
}

/// 原子两步 consume：
///   1. UPDATE ... SET consumed_at = NOW() WHERE 未消费 + 未过期
///   2. SELECT user_id
///
/// 返回 Some(user_id) 当且仅当第一步成功。
pub async fn consume(pool: &DbPool, code: &str) -> Result<Option<String>, sqlx::Error> {
    let store = SqlTokenStore::new(pool.clone());
    consume_with_store(&store, code)
        .await
        .map_err(TokenStoreError::into_sqlx_error)
}
