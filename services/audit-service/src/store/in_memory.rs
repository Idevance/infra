use crate::models::OperationLog;
use crate::store::{AuditEventStore, AuditStoreError, OperationLogStore, RetentionCounts};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use idevance_common_event::Envelope;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Only `received_at` is observable through the upsert semantics (a repeat
/// persist refreshes it; payload fields are NOT overwritten) — the SQL row
/// shape is covered by the contract/pg_roundtrip suites.
#[derive(Debug, Clone)]
struct StoredEvent {
    received_at: DateTime<Utc>,
}

#[derive(Debug, Default)]
struct EventState {
    events: HashMap<uuid::Uuid, StoredEvent>,
    forced_error: Option<String>,
}

/// Pure in-memory `AuditEventStore` (WP-1C-S5).
///
/// Mirrors the SQL upsert semantics: the first insert creates the row, a
/// repeat `persist` with the same `event_id` only refreshes `received_at`
/// (MySQL `ON DUPLICATE KEY UPDATE received_at` / PG `ON CONFLICT DO UPDATE`
/// — the payload is NOT overwritten).
#[derive(Clone, Default)]
pub struct InMemoryAuditEventStore {
    state: Arc<Mutex<EventState>>,
}

impl InMemoryAuditEventStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rows currently stored (event_ids).
    pub fn event_count(&self) -> usize {
        self.state
            .lock()
            .expect("in-memory store lock poisoned")
            .events
            .len()
    }

    /// Inject a backend error for subsequent calls (pass `None` to clear).
    pub fn set_forced_error(&self, err: Option<String>) {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        guard.forced_error = err;
    }
}

#[async_trait]
impl AuditEventStore for InMemoryAuditEventStore {
    async fn persist(&self, env: &Envelope<serde_json::Value>) -> Result<(), AuditStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        if let Some(ref msg) = guard.forced_error {
            return Err(AuditStoreError::Backend(msg.clone()));
        }
        guard
            .events
            .entry(env.event_id)
            .and_modify(|e| e.received_at = Utc::now())
            .or_insert_with(|| StoredEvent {
                received_at: Utc::now(),
            });
        Ok(())
    }
}

#[derive(Debug, Default)]
struct LogState {
    logs: Vec<OperationLog>,
    forced_error: Option<String>,
}

/// Pure in-memory `OperationLogStore` (WP-1C-S5): exact-match filters, parsed
/// time bounds, pagination, and the retention COUNT tiers mirrored from the
/// SQL implementation. Seed rows via [`seed_log`].
#[derive(Clone, Default)]
pub struct InMemoryOperationLogStore {
    state: Arc<Mutex<LogState>>,
}

impl InMemoryOperationLogStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seed one operation log row (test-side INSERT replacement).
    pub fn seed_log(&self, log: OperationLog) {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        guard.logs.push(log);
    }

    /// Inject a backend error for subsequent calls (pass `None` to clear).
    pub fn set_forced_error(&self, err: Option<String>) {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        guard.forced_error = err;
    }

    fn check(guard: &LogState) -> Result<(), AuditStoreError> {
        if let Some(ref msg) = guard.forced_error {
            return Err(AuditStoreError::Backend(msg.clone()));
        }
        Ok(())
    }

    fn matches(
        log: &OperationLog,
        user_id: Option<&str>,
        action: Option<&str>,
        resource: Option<&str>,
    ) -> bool {
        if let Some(u) = user_id {
            if log.user_id != u {
                return false;
            }
        }
        if let Some(a) = action {
            if log.action != a {
                return false;
            }
        }
        if let Some(r) = resource {
            if log.resource != r {
                return false;
            }
        }
        true
    }
}

#[async_trait]
impl OperationLogStore for InMemoryOperationLogStore {
    async fn get_user_logs(
        &self,
        user_id: &str,
        limit: i64,
    ) -> Result<Vec<OperationLog>, AuditStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check(&guard)?;
        let mut matched: Vec<OperationLog> = guard
            .logs
            .iter()
            .filter(|l| l.user_id == user_id)
            .cloned()
            .collect();
        matched.sort_by_key(|l| std::cmp::Reverse(l.created_at));
        Ok(matched.into_iter().take(limit.max(0) as usize).collect())
    }

    async fn get_by_id(&self, id: i64) -> Result<Option<OperationLog>, AuditStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check(&guard)?;
        Ok(guard.logs.iter().find(|l| l.id == id).cloned())
    }

    async fn count(
        &self,
        user_id: Option<&str>,
        action: Option<&str>,
        resource: Option<&str>,
    ) -> Result<i64, AuditStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check(&guard)?;
        Ok(guard
            .logs
            .iter()
            .filter(|l| Self::matches(l, user_id, action, resource))
            .count() as i64)
    }

    async fn query(
        &self,
        user_id: Option<&str>,
        action: Option<&str>,
        resource: Option<&str>,
        start_time: Option<DateTime<Utc>>,
        end_time: Option<DateTime<Utc>>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<OperationLog>, AuditStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check(&guard)?;
        let mut matched: Vec<OperationLog> = guard
            .logs
            .iter()
            .filter(|l| {
                Self::matches(l, user_id, action, resource)
                    && start_time.is_none_or(|s| l.created_at >= s)
                    && end_time.is_none_or(|e| l.created_at <= e)
            })
            .cloned()
            .collect();
        matched.sort_by_key(|l| std::cmp::Reverse(l.created_at));
        let start = offset.max(0) as usize;
        Ok(matched
            .into_iter()
            .skip(start)
            .take(limit.max(0) as usize)
            .collect())
    }

    async fn retention_counts(
        &self,
        hot_cutoff: DateTime<Utc>,
        warm_cutoff: DateTime<Utc>,
        cold_cutoff: DateTime<Utc>,
    ) -> Result<RetentionCounts, AuditStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check(&guard)?;
        let hot = guard
            .logs
            .iter()
            .filter(|l| l.created_at >= hot_cutoff)
            .count() as i64;
        let warm = guard
            .logs
            .iter()
            .filter(|l| l.created_at < hot_cutoff && l.created_at >= warm_cutoff)
            .count() as i64;
        let cold = guard
            .logs
            .iter()
            .filter(|l| l.created_at < warm_cutoff && l.created_at >= cold_cutoff)
            .count() as i64;
        let expired = guard
            .logs
            .iter()
            .filter(|l| l.created_at < cold_cutoff)
            .count() as i64;
        Ok(RetentionCounts {
            hot,
            warm,
            cold,
            expired,
        })
    }
}
