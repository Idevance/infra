pub mod mysql;
pub mod oauth_client;

/// Compiled unconditionally (WP-1C-S1 follow-up): HTTP-layer tests inject the
/// in-memory stores to run without a database, so they must exist in the
/// default test build that CI runs. No production code path references them.
pub mod in_memory;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use thiserror::Error;

pub use mysql::SqlTokenStore;
pub use oauth_client::SqlOAuthClientStore;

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

    /// Atomically claim a refresh token JTI on first use.
    /// Returns `Ok(true)` if newly claimed, `Ok(false)` if already used (replay),
    /// or `Err` on backend failure (callers MUST fail closed).
    async fn try_mark_refresh_jti(&self, jti: &str, ttl_sec: i64) -> Result<bool, TokenStoreError>;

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

// ---------------------------------------------------------------------------
// OAuth client store (WP-1C-S1)
// ---------------------------------------------------------------------------

/// Update patch for an OAuth client; `None` fields keep their current value.
/// Patch application stays in the service layer (`find` → merge → `update_fields`).
#[derive(Debug, Clone)]
pub struct ClientPatch {
    pub name: Option<String>,
    pub permissions: Option<Vec<String>>,
    pub grant_types: Option<Vec<String>>,
    pub access_token_ttl_sec: Option<i64>,
    pub refresh_token_ttl_sec: Option<i64>,
    pub status: Option<String>,
}

/// Read model of an OAuth client row without the secret hash.
#[derive(Debug, Clone)]
pub struct ClientView {
    pub client_id: String,
    pub name: String,
    pub permissions: Vec<String>,
    pub grant_types: Vec<String>,
    pub access_token_ttl_sec: i64,
    pub refresh_token_ttl_sec: i64,
    pub status: String,
    pub user_id: Option<String>,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl From<crate::models::oauth_client::ClientRow> for ClientView {
    fn from(r: crate::models::oauth_client::ClientRow) -> Self {
        Self {
            client_id: r.client_id,
            name: r.name,
            permissions: r.permissions.0,
            grant_types: r.grant_types.0,
            access_token_ttl_sec: r.access_token_ttl_sec,
            refresh_token_ttl_sec: r.refresh_token_ttl_sec,
            status: r.status,
            user_id: r.user_id,
            expires_at: r.expires_at,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

/// Unified error type for `OAuthClientStore` implementations.
#[derive(Debug, Error)]
pub enum OAuthClientStoreError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("store backend error: {0}")]
    Backend(String),
}

impl OAuthClientStoreError {
    /// Convert back to `sqlx::Error` for legacy `&DbPool` service entrypoints
    /// without losing the original `sqlx::Error` variant when backed by SQL.
    pub fn into_sqlx_error(self) -> sqlx::Error {
        match self {
            OAuthClientStoreError::Database(e) => e,
            OAuthClientStoreError::Backend(msg) => sqlx::Error::Protocol(msg),
        }
    }
}

/// Persistence contract for `token_oauth_clients` (single-table CRUD, no
/// transactions, no row locks — WP-1C-S1 slice).
#[async_trait]
pub trait OAuthClientStore: Send + Sync {
    async fn find(
        &self,
        client_id: &str,
    ) -> Result<Option<crate::models::oauth_client::Client>, OAuthClientStoreError>;

    /// Bare insert; a duplicate `client_id` PK is an error (mirrors SQL
    /// duplicate-key semantics — exactly one concurrent winner).
    async fn insert(
        &self,
        client: &crate::models::oauth_client::Client,
    ) -> Result<(), OAuthClientStoreError>;

    async fn count(&self) -> Result<i64, OAuthClientStoreError>;

    /// Paged listing; `keyword` matches `client_id` OR `name` via `LIKE %kw%`,
    /// `status` filters exactly, results ordered by `created_at DESC`.
    async fn list(
        &self,
        keyword: Option<&str>,
        status: Option<&str>,
        page: u32,
        size: u32,
    ) -> Result<(Vec<ClientView>, i64), OAuthClientStoreError>;

    /// Full-field update (patch already merged by the service layer).
    /// `updated_at` is written explicitly with `Utc::now()` by SQL
    /// implementations (preserving the current behavior that avoids reliance
    /// on MySQL's column-level `ON UPDATE CURRENT_TIMESTAMP`).
    #[allow(clippy::too_many_arguments)]
    async fn update_fields(
        &self,
        client_id: &str,
        name: String,
        permissions: Vec<String>,
        grant_types: Vec<String>,
        access_token_ttl_sec: i64,
        refresh_token_ttl_sec: i64,
        status: String,
    ) -> Result<bool, OAuthClientStoreError>;

    /// Rotate the stored secret hash; returns `false` when the client is unknown.
    async fn update_secret_hash(
        &self,
        client_id: &str,
        secret_hash: &str,
    ) -> Result<bool, OAuthClientStoreError>;

    /// Delete by id; returns whether a row was removed.
    async fn delete(&self, client_id: &str) -> Result<bool, OAuthClientStoreError>;
}
