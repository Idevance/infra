use crate::models::file_info::FileInfo;
use crate::store::{FileListPage, FileMetadataQuery, FileMetadataStore, FileMetadataStoreError};
use async_trait::async_trait;
use digua_jwt_ctx::TenantScope;
use std::sync::{Arc, RwLock};

/// Test-only in-memory implementation of `FileMetadataStore`.
///
/// Compiled only under `#[cfg(any(test, feature = "test-kit"))]` so it never
/// enters default production builds.
#[derive(Debug, Default, Clone)]
pub struct InMemoryFileMetadataStore {
    rows: Arc<RwLock<Vec<FileInfo>>>,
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
                    if let Some(substr) = filename_filter {
                        if !row.filename.contains(substr) {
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
}
