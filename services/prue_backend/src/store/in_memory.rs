use crate::store::{MenuConfigRow, MenuConfigStore, MenuConfigStoreError, NewMenuConfig};
use async_trait::async_trait;
use chrono::Utc;
use std::sync::{Arc, Mutex};

/// Internal row: the store's `MenuConfigRow` (which mirrors the SQL SELECT
/// column set, `deleted_at` excluded) plus the soft-delete marker kept aside.
#[derive(Debug, Clone)]
struct MemRow {
    row: MenuConfigRow,
    deleted_at: Option<chrono::DateTime<Utc>>,
}

#[derive(Debug, Default)]
struct InnerState {
    /// Insertion-ordered rows including soft-deleted ones (max_version must
    /// never rewind).
    rows: Vec<MemRow>,
    forced_error: Option<String>,
}

/// Pure in-memory `MenuConfigStore` (WP-1C-S4 three-dialect template pilot).
///
/// Mirrors the SQL semantics:
/// - soft-deleted rows stay in the container (`deleted_at = Some(_)`) so
///   `max_version` never rewinds (mirroring `COALESCE(MAX(version), 0)` over
///   all rows and the UNIQUE(version) index);
/// - `update_draft` reproduces the optimistic-lock WHERE clause (id + live +
///   `routes_etag = expected`) as an all-or-nothing check returning `false`
///   on any mismatch;
/// - `publish` performs the "deactivate all, then activate target" pair
///   inside one lock — the atomicity mirror of the SQL transaction (survey
///   04 §1.4 whitelist);
/// - no clock injection: rows are stamped with `Utc::now()` (the three
///   dialect clock expressions are a documented C-grade dialect divergence
///   that InMemory does not emulate).
#[derive(Clone, Default)]
pub struct InMemoryMenuConfigStore {
    state: Arc<Mutex<InnerState>>,
}

impl InMemoryMenuConfigStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inject a backend error for subsequent calls (pass `None` to clear).
    pub fn set_forced_error(&self, err: Option<String>) {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        guard.forced_error = err;
    }

    fn check_forced_error(guard: &InnerState) -> Result<(), MenuConfigStoreError> {
        if let Some(ref msg) = guard.forced_error {
            return Err(MenuConfigStoreError::Backend(msg.clone()));
        }
        Ok(())
    }
}

#[async_trait]
impl MenuConfigStore for InMemoryMenuConfigStore {
    async fn list(&self) -> Result<Vec<MenuConfigRow>, MenuConfigStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let mut rows: Vec<MenuConfigRow> = guard
            .rows
            .iter()
            .filter(|r| r.deleted_at.is_none())
            .map(|r| r.row.clone())
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.version));
        Ok(rows)
    }

    async fn get(&self, id: &str) -> Result<Option<MenuConfigRow>, MenuConfigStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        Ok(guard
            .rows
            .iter()
            .find(|r| r.row.id == id && r.deleted_at.is_none())
            .map(|r| r.row.clone()))
    }

    async fn insert_draft(&self, n: &NewMenuConfig) -> Result<(), MenuConfigStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        // Mirror UNIQUE(version) across all rows (including soft-deleted).
        if guard.rows.iter().any(|r| r.row.version == n.version) {
            return Err(MenuConfigStoreError::Backend(format!(
                "duplicate menu config version: {}",
                n.version
            )));
        }
        let now = Utc::now();
        guard.rows.push(MemRow {
            row: MenuConfigRow {
                id: n.id.clone(),
                version: n.version,
                name: n.name.clone(),
                description: n.description.clone(),
                routes_json: n.routes_json.clone(),
                routes_etag: n.routes_etag.clone(),
                status: "draft".to_string(),
                is_active: false,
                created_by: n.created_by.clone(),
                created_at: now,
                updated_at: now,
                published_at: None,
            },
            deleted_at: None,
        });
        Ok(())
    }

    async fn update_draft(
        &self,
        id: &str,
        name: String,
        description: Option<String>,
        routes_json: String,
        new_etag: String,
        expected_etag: &str,
    ) -> Result<bool, MenuConfigStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let now = Utc::now();
        let Some(mem) = guard.rows.iter_mut().find(|r| {
            r.row.id == id && r.deleted_at.is_none() && r.row.routes_etag == expected_etag
        }) else {
            return Ok(false);
        };
        mem.row.name = name;
        mem.row.description = description;
        mem.row.routes_json = routes_json;
        mem.row.routes_etag = new_etag;
        mem.row.updated_at = now;
        Ok(true)
    }

    async fn publish(&self, id: &str) -> Result<(), MenuConfigStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        // Atomic switch under a single lock (mirrors the SQL transaction).
        let now = Utc::now();
        for mem in guard.rows.iter_mut().filter(|r| r.deleted_at.is_none()) {
            mem.row.is_active = false;
        }
        if let Some(mem) = guard
            .rows
            .iter_mut()
            .find(|r| r.row.id == id && r.deleted_at.is_none())
        {
            mem.row.status = "published".to_string();
            mem.row.is_active = true;
            mem.row.published_at = Some(now);
            mem.row.updated_at = now;
        }
        Ok(())
    }

    async fn soft_delete(&self, id: &str) -> Result<bool, MenuConfigStoreError> {
        let mut guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        let now = Utc::now();
        let Some(mem) = guard
            .rows
            .iter_mut()
            .find(|r| r.row.id == id && r.deleted_at.is_none())
        else {
            return Ok(false);
        };
        mem.deleted_at = Some(now);
        mem.row.updated_at = now;
        Ok(true)
    }

    async fn active_routes(&self) -> Result<Option<String>, MenuConfigStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        Ok(guard
            .rows
            .iter()
            .filter(|r| r.row.is_active && r.deleted_at.is_none())
            .max_by_key(|r| r.row.version)
            .map(|r| r.row.routes_json.clone()))
    }

    async fn max_version(&self) -> Result<i64, MenuConfigStoreError> {
        let guard = self.state.lock().expect("in-memory store lock poisoned");
        Self::check_forced_error(&guard)?;
        Ok(guard.rows.iter().map(|r| r.row.version).max().unwrap_or(0))
    }
}
