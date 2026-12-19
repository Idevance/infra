use crate::models::file_info::FileInfo;
use crate::models::presign_url::PresignUrl;
use crate::store::{FileListPage, FileMetadataQuery, FileMetadataStore, FileMetadataStoreError};
use async_trait::async_trait;
use idevance_jwt_ctx::TenantScope;
use std::sync::{Arc, RwLock};

/// Emulate the production SQL predicate `filename LIKE '%{filter}%'`
/// (see `push_file_filters!` in `sql.rs`) for the `%` and `_` wildcards:
/// - `%` matches zero or more characters, including consecutive `%`,
/// - `_` matches exactly one character — a Unicode scalar value, mirroring
///   the per-character (not per-byte) semantics of utf8mb4 / PostgreSQL
///   LIKE,
/// - every other character matches literally.
///
/// Implemented as an O(len(filename) × len(filter)) dynamic program with
/// O(len(filter)) working memory; no recursion, so no exponential
/// backtracking on pathological patterns.
///
/// Documented dialect gaps (NOT emulated, see contract tests):
/// - Backslash: MySQL (when `NO_BACKSLASH_ESCAPES` is disabled, the default)
///   and PostgreSQL both treat `\` as the default LIKE escape character
///   (verified empirically on MySQL 8.0 / PG 16). This matcher treats `\`
///   as a literal character; filters containing `\` are outside the
///   InMemory contract.
/// - Case sensitivity: this matcher is case-sensitive, which matches
///   PostgreSQL LIKE but NOT MySQL's default `*_ai_ci` collations, where
///   LIKE is case-insensitive. InMemory case behavior does not represent
///   production collations.
fn sql_like_contains(filename: &str, filter: &str) -> bool {
    let mut pattern: Vec<char> = Vec::with_capacity(filter.chars().count() + 2);
    pattern.push('%');
    pattern.extend(filter.chars());
    pattern.push('%');
    let text: Vec<char> = filename.chars().collect();
    like_match(&text, &pattern)
}

/// Classic single-width DP over `(text prefix, pattern prefix)` states:
/// `dp[j] == true` iff `text[..i]` matches `pattern[..j]`. Rolled row by row
/// over the text with only one `Vec<bool>` alive per step.
fn like_match(text: &[char], pattern: &[char]) -> bool {
    let m = pattern.len();
    // Row i=0: the empty text matches only a (possibly empty) leading run of '%'.
    let mut dp: Vec<bool> = {
        let mut row = vec![false; m + 1];
        row[0] = true;
        for j in 1..=m {
            row[j] = row[j - 1] && pattern[j - 1] == '%';
        }
        row
    };
    for &tc in text {
        let mut next = vec![false; m + 1];
        // Empty pattern never matches a non-empty text.
        next[0] = dp[0] && m > 0 && pattern[0] == '%';
        for (j, &pc) in pattern.iter().enumerate() {
            next[j + 1] = match pc {
                '%' => next[j] || dp[j + 1],
                '_' => dp[j],
                c => dp[j] && tc == c,
            };
        }
        dp = next;
    }
    dp[m]
}

/// In-memory implementation of `FileMetadataStore` (test double).
///
/// Compiled unconditionally so the default test build (and CI) can inject it
/// into the HTTP layer; see `store/mod.rs`. No production code path
/// references it.
#[derive(Debug, Default, Clone)]
pub struct InMemoryFileMetadataStore {
    rows: Arc<RwLock<Vec<FileInfo>>>,
    /// Presign audit rows (`file_presign_urls`), WP-1C-S2.
    presigns: Arc<RwLock<Vec<PresignUrl>>>,
    forced_error: Arc<RwLock<Option<String>>>,
}

impl InMemoryFileMetadataStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_files(files: impl IntoIterator<Item = FileInfo>) -> Self {
        let store = Self::new();
        store.insert_many(files);
        store
    }

    /// Insert or replace a metadata row keyed by `file.id`.
    pub fn insert(&self, file: FileInfo) {
        let mut guard = self.rows.write().expect("in-memory rows lock poisoned");
        if let Some(existing) = guard.iter_mut().find(|r| r.id == file.id) {
            *existing = file;
        } else {
            guard.push(file);
        }
    }

    pub fn insert_many(&self, files: impl IntoIterator<Item = FileInfo>) {
        for file in files {
            self.insert(file);
        }
    }

    /// Inject a deterministic backend failure for error-mapping tests.
    pub fn set_error(&self, message: Option<impl Into<String>>) {
        let mut guard = self
            .forced_error
            .write()
            .expect("in-memory forced_error lock poisoned");
        *guard = message.map(Into::into);
    }

    pub fn len(&self) -> usize {
        self.rows
            .read()
            .expect("in-memory rows lock poisoned")
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn check_forced_error(&self) -> Result<(), FileMetadataStoreError> {
        let guard = self
            .forced_error
            .read()
            .expect("in-memory forced_error lock poisoned");
        if let Some(msg) = guard.as_ref() {
            return Err(FileMetadataStoreError::Backend(msg.clone()));
        }
        Ok(())
    }
}

#[allow(clippy::double_must_use)]
#[async_trait]
impl FileMetadataStore for InMemoryFileMetadataStore {
    async fn query_files(
        &self,
        filter: &FileMetadataQuery,
        scope: &TenantScope,
    ) -> Result<FileListPage, FileMetadataStoreError> {
        self.check_forced_error()?;

        let user_filter = filter.user_id.as_deref().filter(|s| !s.is_empty());
        let filename_filter = filter
            .filename_contains
            .as_deref()
            .filter(|s| !s.is_empty());

        let mut matched: Vec<FileInfo> = {
            let guard = self.rows.read().expect("in-memory rows lock poisoned");
            guard
                .iter()
                .filter(|row| {
                    let in_scope = match scope {
                        TenantScope::Single(tid) => row.tenant_id == *tid,
                        TenantScope::CrossTenant => true,
                    };
                    if !in_scope {
                        return false;
                    }
                    // Applied as AND alongside `scope`, matching SQL semantics:
                    // even a direct caller passing Single(a) + narrow_tenant_id=Some(b)
                    // fails closed with zero rows.
                    if let Some(narrow_tid) = filter.narrow_tenant_id {
                        if row.tenant_id != narrow_tid {
                            return false;
                        }
                    }
                    if let Some(uid) = user_filter {
                        if row.user_id.as_deref() != Some(uid) {
                            return false;
                        }
                    }
                    if let Some(pattern) = filename_filter {
                        if !sql_like_contains(&row.filename, pattern) {
                            return false;
                        }
                    }
                    true
                })
                .cloned()
                .collect()
        };

        let total = matched.len() as i64;
        matched.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });

        let start = usize::try_from(filter.offset).unwrap_or(usize::MAX);
        let take = usize::try_from(filter.limit).unwrap_or(0);
        let items = if start >= matched.len() || take == 0 {
            Vec::new()
        } else {
            matched.into_iter().skip(start).take(take).collect()
        };

        Ok(FileListPage { items, total })
    }

    async fn get_file_info(
        &self,
        id: &str,
        scope: &TenantScope,
    ) -> Result<Option<FileInfo>, FileMetadataStoreError> {
        self.check_forced_error()?;

        let guard = self.rows.read().expect("in-memory rows lock poisoned");
        let found = guard
            .iter()
            .find(|row| {
                if row.id != id {
                    return false;
                }
                match scope {
                    TenantScope::Single(tid) => row.tenant_id == *tid,
                    TenantScope::CrossTenant => true,
                }
            })
            .cloned();
        Ok(found)
    }

    // --- write path (WP-1C-S2) ---

    async fn save_file_info(&self, info: &FileInfo) -> Result<(), FileMetadataStoreError> {
        self.check_forced_error()?;
        // Same insert-or-replace-by-id semantics as `insert()` above
        // (WP-1C-02 ruling). Known divergence from the SQL bare INSERT
        // (duplicate PK errors): upload ids are server-generated UUIDs, so a
        // collision is unreachable in practice; documented in the delivery
        // report.
        self.insert(info.clone());
        Ok(())
    }

    async fn delete_file_info(
        &self,
        id: &str,
        scope: &TenantScope,
    ) -> Result<bool, FileMetadataStoreError> {
        self.check_forced_error()?;
        let mut guard = self.rows.write().expect("in-memory rows lock poisoned");
        let in_scope = |row: &FileInfo| match scope {
            TenantScope::Single(tid) => row.tenant_id == *tid,
            TenantScope::CrossTenant => true,
        };
        let before = guard.len();
        guard.retain(|row| !(row.id == id && in_scope(row)));
        Ok(guard.len() < before)
    }

    // check-tenant-scope: intentional bare-id delete (cleanup path).
    async fn delete_file_metadata_by_id(&self, id: &str) -> Result<bool, FileMetadataStoreError> {
        self.check_forced_error()?;
        let mut guard = self.rows.write().expect("in-memory rows lock poisoned");
        let before = guard.len();
        guard.retain(|row| row.id != id);
        Ok(guard.len() < before)
    }

    async fn save_presign_url(&self, presign: &PresignUrl) -> Result<(), FileMetadataStoreError> {
        self.check_forced_error()?;
        self.presigns
            .write()
            .expect("in-memory presigns lock poisoned")
            .push(presign.clone());
        Ok(())
    }

    async fn delete_presign_urls_for_file(
        &self,
        file_id: &str,
    ) -> Result<u64, FileMetadataStoreError> {
        self.check_forced_error()?;
        let mut guard = self
            .presigns
            .write()
            .expect("in-memory presigns lock poisoned");
        let before = guard.len();
        guard.retain(|p| p.file_id != file_id);
        Ok((before - guard.len()) as u64)
    }

    async fn delete_expired_presign_urls(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<u64, FileMetadataStoreError> {
        self.check_forced_error()?;
        let mut guard = self
            .presigns
            .write()
            .expect("in-memory presigns lock poisoned");
        let before = guard.len();
        // Mirror SQL `expires_at <= now` (expired or exactly-at-boundary gone).
        guard.retain(|p| p.expires_at > now);
        Ok((before - guard.len()) as u64)
    }

    async fn find_expired_temporary_files(
        &self,
        now: chrono::DateTime<chrono::Utc>,
        limit: i64,
    ) -> Result<Vec<FileInfo>, FileMetadataStoreError> {
        self.check_forced_error()?;
        let guard = self.rows.read().expect("in-memory rows lock poisoned");
        let mut expired: Vec<FileInfo> = guard
            .iter()
            .filter(|row| row.is_temporary && row.expires_at.is_some_and(|exp| exp <= now))
            .cloned()
            .collect();
        expired.sort_by_key(|f| f.expires_at);
        let take = usize::try_from(limit.max(1)).unwrap_or(usize::MAX);
        Ok(expired.into_iter().take(take).collect())
    }
}
