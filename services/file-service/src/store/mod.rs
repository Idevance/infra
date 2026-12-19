pub mod sql;

/// Compiled unconditionally (WP-1C-S2 follow-up): HTTP-layer tests inject the
/// in-memory store to run without a database, so it must exist in the default
/// test build that CI runs. No production code path references it.
pub mod in_memory;

use crate::error::AppError;
use crate::models::file_info::FileInfo;
use async_trait::async_trait;
use idevance_jwt_ctx::TenantScope;
use thiserror::Error;

pub use sql::SqlFileMetadataStore;

/// Normalized metadata query parameters produced by the service layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMetadataQuery {
    /// Optional tenant narrowing (only populated under `TenantScope::CrossTenant`).
    pub narrow_tenant_id: Option<i64>,
    /// Exact `user_id` match; empty strings are normalized to `None`.
    pub user_id: Option<String>,
    /// Substring filter for `filename`; empty strings are normalized to `None`.
    pub filename_contains: Option<String>,
    /// Clamped page size (`1..=100`).
    pub limit: i64,
    /// Overflow-safe offset (`0..=i64::MAX`).
    pub offset: i64,
}

/// Normalized query parameters paired with clamped page metadata for `PagedFiles`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedFileQuery {
    pub page: u32,
    pub size: u32,
    pub filter: FileMetadataQuery,
}

/// Paged metadata query result returned by `FileMetadataStore::query_files`.
#[derive(Debug, Clone)]
pub struct FileListPage {
    pub items: Vec<FileInfo>,
    pub total: i64,
}

/// Unified error type for `FileMetadataStore` implementations.
#[derive(Debug, Error)]
pub enum FileMetadataStoreError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("store backend error: {0}")]
    Backend(String),
}

impl From<FileMetadataStoreError> for AppError {
    fn from(err: FileMetadataStoreError) -> Self {
        match err {
            FileMetadataStoreError::Database(e) => AppError::from(e),
            FileMetadataStoreError::Backend(_) => {
                AppError::internal("DB_ERR", "database error").with_source(err)
            }
        }
    }
}

/// Persistence contract for file metadata queries and the write path
/// (`file_files` + `file_presign_urls`, WP-1C-S2).
///
/// `scope` is mandatory on every user-facing method so callers and test
/// doubles cannot bypass tenant isolation via omitted or default values.
/// The only scope-less methods are the cleanup/system-maintenance ones, which
/// intentionally span tenants (see `cleanup_expired_with_store`).
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait FileMetadataStore: Send + Sync {
    /// Query paged file metadata and full matching total under the exact same
    /// tenant scope and filter predicates.
    async fn query_files(
        &self,
        filter: &FileMetadataQuery,
        scope: &TenantScope,
    ) -> Result<FileListPage, FileMetadataStoreError>;

    /// Fetch a single file metadata row by id within `scope`.
    /// Returns `Ok(None)` when missing or outside `scope`.
    async fn get_file_info(
        &self,
        id: &str,
        scope: &TenantScope,
    ) -> Result<Option<FileInfo>, FileMetadataStoreError>;

    // --- write path (WP-1C-S2, SQL statements migrated verbatim) ---

    /// Insert a metadata row (`INSERT INTO file_files`, all 12 columns bound
    /// explicitly including `created_at`/`updated_at`).
    async fn save_file_info(&self, info: &FileInfo) -> Result<(), FileMetadataStoreError>;

    /// Delete a metadata row by id within `scope` (user-facing delete path;
    /// SQL uses `where_id` + `and_tenant`). Returns whether a row was removed.
    async fn delete_file_info(
        &self,
        id: &str,
        scope: &TenantScope,
    ) -> Result<bool, FileMetadataStoreError>;

    /// Delete a metadata row by bare id — cleanup/system-maintenance path that
    /// intentionally spans tenants (`DELETE FROM file_files WHERE id = ?`,
    /// no tenant predicate). Not reachable from user-facing routes.
    async fn delete_file_metadata_by_id(&self, id: &str) -> Result<bool, FileMetadataStoreError>;

    /// Insert a presign audit row (`INSERT INTO file_presign_urls`, 7 columns).
    async fn save_presign_url(
        &self,
        presign: &crate::models::presign_url::PresignUrl,
    ) -> Result<(), FileMetadataStoreError>;

    /// Delete all presign rows referencing `file_id` (delete-path preamble;
    /// presign rows reference `file_files` through a foreign key).
    async fn delete_presign_urls_for_file(
        &self,
        file_id: &str,
    ) -> Result<u64, FileMetadataStoreError>;

    /// Delete presign rows whose `expires_at <= now` (expired capabilities are
    /// no longer usable). Returns the number of removed rows.
    async fn delete_expired_presign_urls(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<u64, FileMetadataStoreError>;

    /// Enumerate expired temporary files
    /// (`is_temporary = true AND expires_at IS NOT NULL AND expires_at <= now`,
    /// ordered by `expires_at ASC`, at most `limit.max(1)` rows). System
    /// maintenance query spanning tenants by design.
    async fn find_expired_temporary_files(
        &self,
        now: chrono::DateTime<chrono::Utc>,
        limit: i64,
    ) -> Result<Vec<FileInfo>, FileMetadataStoreError>;
}
