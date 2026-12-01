pub mod sql;

#[cfg(any(test, feature = "test-kit"))]
pub mod in_memory;

use crate::error::AppError;
use crate::models::file_info::FileInfo;
use async_trait::async_trait;
use digua_jwt_ctx::TenantScope;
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

/// Minimal read-only persistence contract for file metadata queries.
///
/// `scope` is mandatory on every method so callers and test doubles cannot
/// bypass tenant isolation via omitted or default values.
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
}
