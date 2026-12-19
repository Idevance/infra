pub mod sql;

/// Compiled unconditionally: CI never passes `--features test-kit`, so the
/// store contract suite must be reachable from the default test build.
/// No production code path references it.
pub mod in_memory;

use crate::error::AppError;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use thiserror::Error;

pub use sql::{SqlAuditEventStore, SqlOperationLogStore};

/// Unified error type for audit store implementations.
#[derive(Debug, Error)]
pub enum AuditStoreError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("store backend error: {0}")]
    Backend(String),
}

impl From<AuditStoreError> for AppError {
    fn from(err: AuditStoreError) -> Self {
        match err {
            AuditStoreError::Database(e) => AppError::from(e),
            // Deliberately sanitized (store template ruling).
            AuditStoreError::Backend(_) => {
                AppError::internal("AUD_STORE_1002", "audit store error")
            }
        }
    }
}

/// Persistence contract for `audit_events` idempotent upsert (WP-1C-S5).
///
/// The DELETE side of retention is **not** part of this store:
/// `RetentionManager::cleanup_sql` string-splices a naive timestamp literal
/// into the DELETE (PG session-timezone sensitive, bypasses bind) and stays
/// on real databases by design (survey 03 §6, C-grade).
#[async_trait]
pub trait AuditEventStore: Send + Sync {
    /// Idempotent upsert keyed by `uk_audit_events_event_id`: first insert
    /// creates the row, repeats only refresh `received_at` (MySQL
    /// `ON DUPLICATE KEY UPDATE` / PG `ON CONFLICT DO UPDATE`, SQL verbatim).
    async fn persist(
        &self,
        env: &idevance_common_event::Envelope<serde_json::Value>,
    ) -> Result<(), AuditStoreError>;
}

/// Retention COUNT tiers returned by `OperationLogStore::retention_counts`
/// (the read half of `cleanup.rs::get_stats`; the DELETE half stays real-DB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionCounts {
    pub hot: i64,
    pub warm: i64,
    pub cold: i64,
    pub expired: i64,
}

/// Read-path persistence contract for `audit_operation_logs` (WP-1C-S5).
///
/// `total` semantics preserved from the original service: filters match the
/// historical behavior (user_id/action/resource only — time bounds never
/// affect the total, only the rows).
#[async_trait]
pub trait OperationLogStore: Send + Sync {
    /// Most recent N logs of a user (`ORDER BY created_at DESC LIMIT ?`).
    async fn get_user_logs(
        &self,
        user_id: &str,
        limit: i64,
    ) -> Result<Vec<crate::models::OperationLog>, AuditStoreError>;

    /// Single log by primary key.
    async fn get_by_id(
        &self,
        id: i64,
    ) -> Result<Option<crate::models::OperationLog>, AuditStoreError>;

    /// Historical total: exact-match filters on user_id/action/resource,
    /// no time bounds.
    async fn count(
        &self,
        user_id: Option<&str>,
        action: Option<&str>,
        resource: Option<&str>,
    ) -> Result<i64, AuditStoreError>;

    /// Paged rows: same exact-match filters plus parsed time bounds
    /// (`created_at >= start_time`, `created_at <= end_time` per the original
    /// SQL), `ORDER BY created_at DESC LIMIT ? OFFSET ?`.
    #[allow(clippy::too_many_arguments)]
    async fn query(
        &self,
        user_id: Option<&str>,
        action: Option<&str>,
        resource: Option<&str>,
        start_time: Option<DateTime<Utc>>,
        end_time: Option<DateTime<Utc>>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<crate::models::OperationLog>, AuditStoreError>;

    /// Retention COUNT tiers over `audit_operation_logs`, bounds verbatim
    /// from `cleanup.rs::get_stats`:
    /// hot `>= hot`, warm `< hot AND >= warm`, cold `< warm AND >= cold`,
    /// expired `< cold`.
    async fn retention_counts(
        &self,
        hot_cutoff: DateTime<Utc>,
        warm_cutoff: DateTime<Utc>,
        cold_cutoff: DateTime<Utc>,
    ) -> Result<RetentionCounts, AuditStoreError>;
}
