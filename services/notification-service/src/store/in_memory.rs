use crate::models::Announcement;
use crate::store::{
    AnnouncementReadStore, AnnouncementReadStoreError, Clock, ReadOutcome, SystemClock,
};
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// Deterministic manual clock for expiry-boundary testing without `sleep`
/// (token-service store template).
#[derive(Debug, Clone)]
pub struct ManualClock {
    now: Arc<Mutex<DateTime<Utc>>>,
}

impl ManualClock {
    pub fn new(initial: DateTime<Utc>) -> Self {
        Self {
            now: Arc::new(Mutex::new(initial)),
        }
    }

    pub fn from_timestamp(secs: i64) -> Self {
        let dt = DateTime::<Utc>::from_timestamp(secs, 0).expect("valid unix timestamp");
        Self::new(dt)
    }

    pub fn advance_secs(&self, secs: i64) {
        let mut guard = self.now.lock().expect("manual clock lock poisoned");
        *guard += Duration::seconds(secs);
    }

    pub fn set(&self, dt: DateTime<Utc>) {
        let mut guard = self.now.lock().expect("manual clock lock poisoned");
        *guard = dt;
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        // Fixed deterministic epoch: 2026-01-01T00:00:00Z
        Self::from_timestamp(1_767_225_600)
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().expect("manual clock lock poisoned")
    }
}

/// In-memory announcement row (the SQL-side columns `list_for_user` selects).
#[derive(Debug, Clone)]
pub struct SeedAnnouncement {
    pub id: i64,
    pub tenant_id: i64,
    pub title: String,
    pub body: String,
    pub publish_at: DateTime<Utc>,
    pub expire_at: Option<DateTime<Utc>>,
    pub pinned: bool,
    pub popover: bool,
    pub status: String,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Default)]
struct InnerState {
    announcements: HashMap<i64, SeedAnnouncement>,
    deliveries: HashSet<(i64, String)>,
    reads: HashSet<(i64, String)>,
    forced_error: Option<String>,
}

/// Pure in-memory `AnnouncementReadStore` for fast, isolated, database-free
/// business tests.
///
/// Mirrors `SqlAnnouncementReadStore` semantics:
/// - `list_for_user`: deliveries ∩ announcements with tenant + published +
///   pinned? + active(expire) filters, ordered `pinned DESC, publish_at DESC,
///   id DESC`, `read` back-filled from the reads set, COUNT with the same
///   predicates.
/// - `mark_delivered_read`: the SQL flow is write-first
///   (`INSERT .. SELECT` with the accessible predicate embedded) then
///   classify; the single-locked in-memory equivalent computes the same
///   three-state outcome atomically.
/// - upsert affected semantics: first insert yields 1, repeat yields 0
///   (MySQL `INSERT IGNORE` and PG `ON CONFLICT DO NOTHING` agree).
/// - `expire_at > now` strict inequality: an announcement expiring exactly
///   at `now` is already expired (mirrors SQL `>`).
#[derive(Clone)]
pub struct InMemoryAnnouncementReadStore {
    state: Arc<Mutex<InnerState>>,
    clock: Arc<dyn Clock>,
}

impl InMemoryAnnouncementReadStore {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            state: Arc::new(Mutex::new(InnerState::default())),
            clock,
        }
    }

    /// Real-clock store (for contract parity with the SQL arm, where `NOW()`
    /// is the database wall clock pinned to UTC).
    pub fn with_system_clock() -> Self {
        Self::new(Arc::new(SystemClock))
    }

    /// Create an isolated store paired with its own `ManualClock`.
    pub fn with_manual_clock() -> (Self, Arc<ManualClock>) {
        let clock = Arc::new(ManualClock::default());
        let store = Self::new(clock.clone());
        (store, clock)
    }

    /// Seed one announcement row (test-side INSERT replacement).
    pub fn seed_announcement(&self, row: SeedAnnouncement) {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        guard.announcements.insert(row.id, row);
    }

    /// Seed one delivery row (`ntf_announcement_deliveries`).
    pub fn seed_delivery(&self, announcement_id: i64, user_id: &str) {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        guard
            .deliveries
            .insert((announcement_id, user_id.to_string()));
    }

    /// Inject a backend error for subsequent calls (pass `None` to clear).
    pub fn set_forced_error(&self, err: Option<String>) {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        guard.forced_error = err;
    }

    fn check_forced_error(guard: &InnerState) -> Result<(), AnnouncementReadStoreError> {
        if let Some(ref msg) = guard.forced_error {
            return Err(AnnouncementReadStoreError::Backend(msg.clone()));
        }
        Ok(())
    }

    /// Shared `list_for_user` predicate (tenant + published + pinned? +
    /// active(expire)), mirroring `push_user_filters`.
    fn matches(
        ann: &SeedAnnouncement,
        tenant_id: i64,
        pinned: Option<bool>,
        active: bool,
        now: DateTime<Utc>,
    ) -> bool {
        if ann.tenant_id != tenant_id || ann.status != "published" {
            return false;
        }
        if let Some(p) = pinned {
            if ann.pinned != p {
                return false;
            }
        }
        if active {
            // SQL: expire_at IS NULL OR expire_at > NOW() — strict inequality.
            if !ann.expire_at.is_none_or(|exp| exp > now) {
                return false;
            }
        }
        true
    }
}

#[async_trait]
impl AnnouncementReadStore for InMemoryAnnouncementReadStore {
    async fn list_for_user(
        &self,
        user_id: &str,
        tenant_id: i64,
        pinned: Option<bool>,
        active: bool,
        page: u32,
        size: u32,
    ) -> Result<(Vec<Announcement>, i64), AnnouncementReadStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let now = self.clock.now();
        let offset = ((page - 1) * size) as i64;

        let mut matched: Vec<&SeedAnnouncement> = guard
            .announcements
            .values()
            .filter(|ann| {
                // JOIN deliveries ON d.announcement_id = a.id WHERE d.user_id = ?
                guard.deliveries.contains(&(ann.id, user_id.to_string()))
                    && Self::matches(ann, tenant_id, pinned, active, now)
            })
            .collect();
        let total = matched.len() as i64;
        matched.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.publish_at.cmp(&a.publish_at))
                .then_with(|| b.id.cmp(&a.id))
        });
        let read_ids: HashSet<i64> = guard
            .reads
            .iter()
            .filter(|(_, u)| u == user_id)
            .map(|(id, _)| *id)
            .collect();
        let items = matched
            .into_iter()
            .skip(offset.max(0) as usize)
            .take(size as usize)
            .map(|ann| Announcement {
                id: ann.id,
                title: ann.title.clone(),
                body: ann.body.clone(),
                publish_at: ann.publish_at,
                expire_at: ann.expire_at,
                pinned: ann.pinned,
                popover: ann.popover,
                status: crate::models::Status::Published,
                created_by: ann.created_by.clone(),
                created_at: ann.created_at,
                read: read_ids.contains(&ann.id),
            })
            .collect();
        Ok((items, total))
    }

    async fn mark_all_read(
        &self,
        user_id: &str,
        tenant_id: i64,
    ) -> Result<u64, AnnouncementReadStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let now = self.clock.now();
        let targets: Vec<i64> = guard
            .announcements
            .values()
            .filter(|ann| {
                guard.deliveries.contains(&(ann.id, user_id.to_string()))
                    && Self::matches(ann, tenant_id, None, true, now)
            })
            .map(|ann| ann.id)
            .collect();
        let mut affected = 0u64;
        for id in targets {
            // upsert semantics: first insert counts, repeat does not.
            if guard.reads.insert((id, user_id.to_string())) {
                affected += 1;
            }
        }
        Ok(affected)
    }

    async fn mark_delivered_read(
        &self,
        ann_id: i64,
        user_id: &str,
        tenant_id: i64,
    ) -> Result<ReadOutcome, AnnouncementReadStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let now = self.clock.now();
        let accessible = guard.announcements.get(&ann_id).is_some_and(|ann| {
            guard.deliveries.contains(&(ann.id, user_id.to_string()))
                && Self::matches(ann, tenant_id, None, true, now)
        });
        if accessible && guard.reads.insert((ann_id, user_id.to_string())) {
            return Ok(ReadOutcome::NewlyRead);
        }
        // 0 affected: accessible-and-already-read -> AlreadyRead, else
        // Inaccessible (same classification query semantics as SQL).
        let already_read = accessible && guard.reads.contains(&(ann_id, user_id.to_string()));
        Ok(if already_read {
            ReadOutcome::AlreadyRead
        } else {
            ReadOutcome::Inaccessible
        })
    }

    async fn unread_count(
        &self,
        user_id: &str,
        tenant_id: i64,
    ) -> Result<i64, AnnouncementReadStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let now = self.clock.now();
        Ok(guard
            .announcements
            .values()
            .filter(|ann| {
                guard.deliveries.contains(&(ann.id, user_id.to_string()))
                    && Self::matches(ann, tenant_id, None, true, now)
                    && !guard.reads.contains(&(ann.id, user_id.to_string()))
            })
            .count() as i64)
    }
}
