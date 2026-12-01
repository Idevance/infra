pub mod mysql;

#[cfg(any(test, feature = "test-kit"))]
pub mod in_memory;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use thiserror::Error;

pub use mysql::SqlTokenStore;

/// Clock abstraction for deterministic TTL handling.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

/// Production wall-clock backed by `chrono::Utc::now()`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Unified error type for `TokenStore` implementations.
#[derive(Debug, Error)]
pub enum TokenStoreError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("store backend error: {0}")]
    Backend(String),
}

impl TokenStoreError {
    /// Convert back to `sqlx::Error` for legacy `&DbPool` service entrypoints
    /// without losing the original `sqlx::Error` variant when backed by SQL.
    pub fn into_sqlx_error(self) -> sqlx::Error {
        match self {
            TokenStoreError::Database(e) => e,
            TokenStoreError::Backend(msg) => sqlx::Error::Protocol(msg),
        }
    }
}

/// Minimal persistence contract for token-service ephemeral token state:
/// revoked JTIs, single-use refresh markers, and one-time authorization codes.
#[async_trait]
pub trait TokenStore: Send + Sync {
    /// Record a revoked JTI with a TTL in seconds (idempotent on duplicate JTI).
    async fn revoke_jti(&self, jti: &str, ttl_sec: i64) -> Result<(), TokenStoreError>;

    /// Check whether a JTI is currently revoked and unexpired.
    async fn is_jti_revoked(&self, jti: &str) -> Result<bool, TokenStoreError>;

    /// Record a consumed refresh token JTI with a TTL in seconds (idempotent).
    async fn mark_refresh_jti(&self, jti: &str, ttl_sec: i64) -> Result<(), TokenStoreError>;

    /// Check whether a refresh token JTI has been marked and is unexpired.
    async fn is_refresh_jti_marked(&self, jti: &str) -> Result<bool, TokenStoreError>;

    /// Store an authorization code bound to `user_id` with a TTL in seconds (idempotent).
    async fn save_auth_code(
        &self,
        code: &str,
        user_id: &str,
        ttl_sec: i64,
    ) -> Result<(), TokenStoreError>;

    /// Atomically consume an unexpired, unconsumed authorization code once.
    /// Returns `Ok(Some(user_id))` only to the single winning caller.
    async fn consume_auth_code(&self, code: &str) -> Result<Option<String>, TokenStoreError>;
}
