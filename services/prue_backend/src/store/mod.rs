pub mod sql;

/// Compiled unconditionally: CI never passes `--features test-kit`, so the
/// store contract suite must be reachable from the default test build.
/// No production code path references it.
pub mod in_memory;

use crate::error::AppError;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use thiserror::Error;

pub use sql::SqlMenuConfigStore;

impl From<MenuConfigStoreError> for AppError {
    fn from(err: MenuConfigStoreError) -> Self {
        match err {
            MenuConfigStoreError::Database(e) => AppError::Database(e),
            // Deliberately sanitized (store template ruling).
            MenuConfigStoreError::Backend(_) => {
                AppError::Conflict("menu config store error".to_string())
            }
        }
    }
}

/// Unified error type for `MenuConfigStore` implementations.
#[derive(Debug, Error)]
pub enum MenuConfigStoreError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("store backend error: {0}")]
    Backend(String),
}

/// One `prue_menu_configs` row as decoded by the store (the `routes_json`
/// column arrives as a string via the dialect-specific JSON→text expression).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MenuConfigRow {
    pub id: String,
    pub version: i64,
    pub name: String,
    pub description: Option<String>,
    pub routes_json: String,
    pub routes_etag: String,
    pub status: String,
    pub is_active: bool,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub published_at: Option<DateTime<Utc>>,
}

/// Values for a new draft row (status/`is_active`/timestamps are set by the
/// store's INSERT, mirroring the original service SQL verbatim).
#[derive(Debug, Clone)]
pub struct NewMenuConfig {
    pub id: String,
    pub version: i64,
    pub name: String,
    pub description: Option<String>,
    /// Pre-serialized JSON text (the service validates/serializes).
    pub routes_json: String,
    pub routes_etag: String,
    pub created_by: Option<String>,
}

/// Persistence contract for `prue_menu_configs` (WP-1C-S4, three dialects).
///
/// SQL statements are migrated verbatim from `service/menu_config_svc.rs`,
/// including the three-dialect JSON expressions and the publish transaction
/// (survey 04 §1.4 whitelist: the "deactivate all, then activate target" pair
/// must stay atomic — the transaction lives inside the SQL implementation,
/// exactly as before; the InMemory implementation mirrors it as a single
/// locked block).
#[async_trait]
pub trait MenuConfigStore: Send + Sync {
    /// Non-deleted rows ordered by `version DESC`.
    async fn list(&self) -> Result<Vec<MenuConfigRow>, MenuConfigStoreError>;

    /// A single non-deleted row by id.
    async fn get(&self, id: &str) -> Result<Option<MenuConfigRow>, MenuConfigStoreError>;

    /// Insert a draft row (`status='draft'`, `is_active=false`, `created_at`/
    /// `updated_at` = dialect now expression).
    async fn insert_draft(&self, row: &NewMenuConfig) -> Result<(), MenuConfigStoreError>;

    /// Optimistic-lock draft update (`WHERE id AND deleted_at IS NULL AND
    /// routes_etag = ?`); returns whether the row matched and was updated.
    async fn update_draft(
        &self,
        id: &str,
        name: String,
        description: Option<String>,
        routes_json: String,
        new_etag: String,
        expected_etag: &str,
    ) -> Result<bool, MenuConfigStoreError>;

    /// Atomic publish switch (deactivate all → activate target).
    async fn publish(&self, id: &str) -> Result<(), MenuConfigStoreError>;

    /// Soft delete (`deleted_at = now, updated_at = now WHERE id AND
    /// deleted_at IS NULL`); returns whether a live row was deleted.
    async fn soft_delete(&self, id: &str) -> Result<bool, MenuConfigStoreError>;

    /// `routes_json` of the single active row (`is_active=TRUE AND deleted_at
    /// IS NULL ORDER BY version DESC LIMIT 1`); `None` when nothing is active.
    async fn active_routes(&self) -> Result<Option<String>, MenuConfigStoreError>;

    /// `COALESCE(MAX(version), 0)` **including soft-deleted rows** — versions
    /// never reuse numbers (rewind-after-delete would collide with the
    /// UNIQUE(version) index).
    async fn max_version(&self) -> Result<i64, MenuConfigStoreError>;
}
