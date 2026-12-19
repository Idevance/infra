use crate::models::file_info::FileInfo;
use crate::store::{FileListPage, FileMetadataQuery, FileMetadataStore, FileMetadataStoreError};
use async_trait::async_trait;
use idevance_common_db::{
    db_execute, db_qb_execute, db_qb_fetch_all, db_qb_fetch_one, db_qb_fetch_optional, DbPool,
    WithTenantScope,
};
use idevance_jwt_ctx::TenantScope;

/// COUNT(*) result row shared by the list query total.
#[derive(sqlx::FromRow)]
struct CountRow {
    count: i64,
}

/// Append the WHERE fragments shared by the list query and its COUNT twin.
///
/// Written as a macro (not a generic fn) because `QueryBuilder::push_bind`
/// requires per-backend `Encode` bounds that cannot be expressed generically
/// — same rationale as the triplicated `WithTenantScope` impls in
/// `idevance_common_db::scope`. Both call sites below expand this macro so the
/// filter set is identical by construction (COUNT == list semantics).
macro_rules! push_file_filters {
    ($qb:expr, $filter:expr, $scope:expr) => {
        $qb.and_tenant($scope);
        // CrossTenant ops path: optional client-supplied tenant narrowing.
        // Always appended as AND so a direct caller passing Single(a) with
        // narrow_tenant_id=Some(b) still fails closed with zero rows.
        if let Some(tid) = $filter.narrow_tenant_id {
            $qb.push(" AND tenant_id = ").push_bind(tid);
        }
        if let Some(user_id) = $filter.user_id.as_deref().filter(|s| !s.is_empty()) {
            $qb.push(" AND user_id = ").push_bind(user_id.to_string());
        }
        // Fuzzy match, mirroring iam_service list conventions (username LIKE).
        // Empty string is treated as "filter not provided".
        if let Some(filename) = $filter
            .filename_contains
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            $qb.push(" AND filename LIKE ")
                .push_bind(format!("%{filename}%"));
        }
    };
}

/// Production SQL implementation of `FileMetadataStore` backed by `DbPool`
/// (MySQL and PostgreSQL dialects).
#[derive(Clone)]
pub struct SqlFileMetadataStore {
    pool: DbPool,
}

impl SqlFileMetadataStore {
    pub fn new(pool: DbPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &DbPool {
        &self.pool
    }
}

#[allow(clippy::double_must_use)]
#[async_trait]
impl FileMetadataStore for SqlFileMetadataStore {
    // check-tenant-scope: delegated (push_file_filters! applies qb.and_tenant(scope) to both queries)
    async fn query_files(
        &self,
        filter: &FileMetadataQuery,
        scope: &TenantScope,
    ) -> Result<FileListPage, FileMetadataStoreError> {
        let total: i64 = db_qb_fetch_one!(&self.pool, CountRow, |qb| {
            qb.push("SELECT COUNT(*) AS count FROM file_files WHERE 1=1");
            push_file_filters!(qb, filter, scope);
        })?
        .count;

        let items: Vec<FileInfo> = db_qb_fetch_all!(&self.pool, FileInfo, |qb| {
            qb.push("SELECT * FROM file_files WHERE 1=1");
            push_file_filters!(qb, filter, scope);
            qb.push(" ORDER BY created_at DESC LIMIT ")
                .push_bind(filter.limit);
            qb.push(" OFFSET ").push_bind(filter.offset);
        })?;

        Ok(FileListPage { items, total })
    }

    async fn get_file_info(
        &self,
        id: &str,
        scope: &TenantScope,
    ) -> Result<Option<FileInfo>, FileMetadataStoreError> {
        let info: Option<FileInfo> = db_qb_fetch_optional!(&self.pool, FileInfo, |qb| {
            qb.push("SELECT * FROM file_files");
            qb.where_id(id);
            qb.and_tenant(scope);
        })?;
        Ok(info)
    }

    // --- write path (WP-1C-S2): statements migrated verbatim from
    // `services/file.rs` (save_file_info / delete_file_info / save_presign_url
    // / delete / cleanup_expired) ---

    async fn save_file_info(&self, info: &FileInfo) -> Result<(), FileMetadataStoreError> {
        db_execute!(
            &self.pool,
            r#"INSERT INTO file_files
               (id, filename, content_type, size, hash, storage_path, tenant_id, user_id, is_temporary, expires_at, created_at, updated_at)
               VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
            &info.id,
            &info.filename,
            &info.content_type,
            info.size,
            &info.hash,
            &info.storage_path,
            info.tenant_id,
            &info.user_id,
            info.is_temporary,
            info.expires_at,
            info.created_at,
            info.updated_at
        )?;
        Ok(())
    }

    // check-tenant-scope: and_tenant applied via qb.and_tenant(scope)
    async fn delete_file_info(
        &self,
        id: &str,
        scope: &TenantScope,
    ) -> Result<bool, FileMetadataStoreError> {
        let affected = db_qb_execute!(&self.pool, |qb| {
            qb.push("DELETE FROM file_files");
            qb.where_id(id);
            qb.and_tenant(scope);
        })?;
        Ok(affected > 0)
    }

    // check-tenant-scope: intentional bare-id delete (cleanup system
    // maintenance spans tenants; not reachable from user-facing routes).
    async fn delete_file_metadata_by_id(&self, id: &str) -> Result<bool, FileMetadataStoreError> {
        let affected = db_execute!(&self.pool, "DELETE FROM file_files WHERE id = ?", id)?;
        Ok(affected > 0)
    }

    async fn save_presign_url(
        &self,
        presign: &crate::models::presign_url::PresignUrl,
    ) -> Result<(), FileMetadataStoreError> {
        db_execute!(
            &self.pool,
            r#"INSERT INTO file_presign_urls
               (id, file_id, operation, url, expires_at, created_by, created_at)
               VALUES (?, ?, ?, ?, ?, ?, ?)"#,
            &presign.id,
            &presign.file_id,
            &presign.operation,
            &presign.url,
            presign.expires_at,
            &presign.created_by,
            presign.created_at
        )?;
        Ok(())
    }

    async fn delete_presign_urls_for_file(
        &self,
        file_id: &str,
    ) -> Result<u64, FileMetadataStoreError> {
        let affected = db_execute!(
            &self.pool,
            "DELETE FROM file_presign_urls WHERE file_id = ?",
            file_id
        )?;
        Ok(affected as u64)
    }

    async fn delete_expired_presign_urls(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<u64, FileMetadataStoreError> {
        let affected = db_execute!(
            &self.pool,
            "DELETE FROM file_presign_urls WHERE expires_at <= ?",
            &now
        )?;
        Ok(affected as u64)
    }

    async fn find_expired_temporary_files(
        &self,
        now: chrono::DateTime<chrono::Utc>,
        limit: i64,
    ) -> Result<Vec<FileInfo>, FileMetadataStoreError> {
        let expired: Vec<FileInfo> = db_qb_fetch_all!(&self.pool, FileInfo, |qb| {
            qb.push("SELECT * FROM file_files WHERE is_temporary = ");
            qb.push_bind(true);
            qb.push(" AND expires_at IS NOT NULL AND expires_at <= ");
            qb.push_bind(now);
            qb.push(" ORDER BY expires_at ASC LIMIT ")
                .push_bind(limit.max(1));
        })?;
        Ok(expired)
    }
}
