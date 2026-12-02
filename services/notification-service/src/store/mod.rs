pub mod sql;

#[cfg(any(test, feature = "test-kit"))]
pub mod in_memory;

use crate::error::AppError;
use crate::models::Announcement;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use thiserror::Error;

pub use sql::SqlAnnouncementReadStore;

/// Clock abstraction for deterministic expiry handling (token-service store
/// template, WP-1C-S3).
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

/// Unified error type for `AnnouncementReadStore` implementations.
#[derive(Debug, Error)]
pub enum AnnouncementReadStoreError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("store backend error: {0}")]
    Backend(String),
}

impl From<AnnouncementReadStoreError> for AppError {
    fn from(err: AnnouncementReadStoreError) -> Self {
        match err {
            AnnouncementReadStoreError::Database(e) => AppError::Db(e),
            // Deliberately sanitized: the injected message must not leak into
            // HTTP responses (file-service store template ruling).
            AnnouncementReadStoreError::Backend(_) => {
                AppError::Internal(anyhow::anyhow!("announcement read store error"))
            }
        }
    }
}

/// `mark_delivered_read` 三态结果（自 `db.rs` 移入，db.rs re-export 保路径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOutcome {
    /// 本次新增了已读记录。
    NewlyRead,
    /// 公告对当前用户可访问，且此前已标记过（幂等重复）。
    AlreadyRead,
    /// 公告不存在 / 未投递给本人 / 跨租户 / 未发布（含已撤销）/ 已过期。
    Inaccessible,
}

/// Read-view persistence contract for user-facing announcements
/// (WP-1C-S3): user listing, read marking, and unread counting.
///
/// NOT covered by this store (whitelist, survey 04 §5): publish chains,
/// membership projection, and welcome flows keep their real-DB tests.
///
/// Clock note: SQL implementations evaluate the `expire_at > NOW()` /
/// `NOW()` predicates inside the database (verbatim production SQL); the
/// session timezone is pinned to UTC by `init_pool_with`, so the InMemory
/// `Clock` (`Utc`) mirrors the same semantics.
#[async_trait]
pub trait AnnouncementReadStore: Send + Sync {
    /// Paged announcements delivered to `user_id` in `tenant_id`, published
    /// only, optionally filtered by `pinned` / active (unexpired), ordered by
    /// `pinned DESC, publish_at DESC, id DESC`; each item carries the user's
    /// `read` flag back-filled from `ntf_announcement_reads`.
    async fn list_for_user(
        &self,
        user_id: &str,
        tenant_id: i64,
        pinned: Option<bool>,
        active: bool,
        page: u32,
        size: u32,
    ) -> Result<(Vec<Announcement>, i64), AnnouncementReadStoreError>;

    /// Marks every currently-delivered, unexpired announcement **in the
    /// user's tenant** as read (upsert; returns affected rows — 1 for first
    /// inserts, 0 when nothing changed, matching both dialects).
    async fn mark_all_read(
        &self,
        user_id: &str,
        tenant_id: i64,
    ) -> Result<u64, AnnouncementReadStoreError>;

    /// Marks a single announcement read with three-state outcome.
    async fn mark_delivered_read(
        &self,
        ann_id: i64,
        user_id: &str,
        tenant_id: i64,
    ) -> Result<ReadOutcome, AnnouncementReadStoreError>;

    /// Unread count: delivered + published + unexpired − already read, all
    /// scoped to the user's tenant (same predicates as `list_for_user` with
    /// `active=true` and `mark_all_read`).
    async fn unread_count(
        &self,
        user_id: &str,
        tenant_id: i64,
    ) -> Result<i64, AnnouncementReadStoreError>;
}
