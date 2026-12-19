use crate::error::{AppError, AppErrorExt, AppResult};
use crate::models::file_info::{FileInfo, PagedFiles, QueryFiles, UploadFileMeta};
use crate::models::presign_url::{
    CreatePresignUrl, PresignOperation, PresignUrl, PresignUrlResponse,
};
use crate::storage::object_store::ObjectStore;
use crate::store::{
    FileMetadataQuery, FileMetadataStore, NormalizedFileQuery, SqlFileMetadataStore,
};
use bytes::Bytes;
use idevance_common_db::DbPool;
use idevance_jwt_ctx::TenantScope;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use uuid::Uuid;

/// Normalize raw list query parameters and apply `TenantScope` narrowing rules.
///
/// Pure synchronous logic with zero database or store dependencies:
/// - `page`: defaults to 1, clamped to `>= 1`.
/// - `size`: defaults to 20, clamped to `1..=100`.
/// - `offset`: computed in `u64` with `saturating_mul` and capped at `i64::MAX`
///   to prevent `u32` overflow or negative SQL `OFFSET`.
/// - `narrow_tenant_id`: under `TenantScope::CrossTenant`, parses optional
///   client `tenant_id` as a non-negative `i64` (invalid/negative/empty returns
///   `FILE_QUERY_2005`); under `TenantScope::Single(_)`, always `None` so
///   client parameters can never override or widen tenant isolation.
/// - `user_id` / `filename_contains`: empty strings normalize to `None`.
pub fn normalize_file_query(
    query: &QueryFiles,
    scope: &TenantScope,
) -> AppResult<NormalizedFileQuery> {
    let page = query.page.unwrap_or(1).max(1);
    let size = query.size.unwrap_or(20).clamp(1, 100);
    // 宽整数计算避免 u32 乘法溢出（HTTP 可传 page=u32::MAX）。
    // page >= 1 由上面的 max(1) 保证；saturating_mul 再兜底，
    // min(i64::MAX) 保证转 i64 不回绕、不产生负 OFFSET。
    let offset = (u64::from(page) - 1)
        .saturating_mul(u64::from(size))
        .min(i64::MAX as u64) as i64;

    // CrossTenant（平台运维通道，见 tenant_isolation_test 的 mesh-only
    // ruling）下客户端 tenant_id 仅作**可选收窄**；Single scope 时它被
    // and_tenant 强制覆盖，不可越权。非法值显式 400（不静默吞掉格式错误）。
    let narrow_tenant_id = match scope {
        TenantScope::CrossTenant => match query.tenant_id.as_deref() {
            None => None,
            Some(raw) => {
                let tid: i64 = raw.parse().map_err(|_| {
                    AppError::bad_request(
                        "FILE_QUERY_2005",
                        "tenant_id must be a non-negative integer",
                    )
                })?;
                if tid < 0 {
                    return Err(AppError::bad_request(
                        "FILE_QUERY_2005",
                        "tenant_id must be a non-negative integer",
                    ));
                }
                Some(tid)
            }
        },
        TenantScope::Single(_) => None,
    };

    let user_id = query
        .user_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let filename_contains = query
        .filename
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    Ok(NormalizedFileQuery {
        page,
        size,
        filter: FileMetadataQuery {
            narrow_tenant_id,
            user_id,
            filename_contains,
            limit: i64::from(size),
            offset,
        },
    })
}

/// Execute `query_files` business logic against any `FileMetadataStore`.
// check-tenant-scope: delegated (scope enforced by normalize_file_query and FileMetadataStore::query_files)
pub async fn query_files_with_store<S: FileMetadataStore + ?Sized>(
    store: &S,
    query: QueryFiles,
    scope: &TenantScope,
) -> AppResult<PagedFiles> {
    let normalized = normalize_file_query(&query, scope)?;
    let page_result = store.query_files(&normalized.filter, scope).await?;
    Ok(PagedFiles {
        items: page_result.items,
        total: page_result.total,
        page: normalized.page,
        size: normalized.size,
    })
}

/// Execute `get_file_info` business logic against any `FileMetadataStore`.
// check-tenant-scope: delegated (scope enforced by FileMetadataStore::get_file_info)
pub async fn get_file_info_with_store<S: FileMetadataStore + ?Sized>(
    store: &S,
    id: &str,
    scope: &TenantScope,
) -> AppResult<FileInfo> {
    let info = store.get_file_info(id, scope).await?;
    info.ok_or_else(|| AppError::file_not_found(id))
}

/// Execute the full upload business logic against any `FileMetadataStore`
/// (WP-1C-S2): size limit, scope ruling, temporary TTL, SHA-256 over the
/// uploaded bytes, object write, metadata persistence, and the compensating
/// object delete when persistence fails.
// check-tenant-scope: delegated (tenant_id only from the verified TenantScope, fail-closed)
pub async fn upload_with_store<S: FileMetadataStore + ?Sized>(
    store: &S,
    storage: &dyn ObjectStore,
    data: Bytes,
    meta: UploadFileMeta,
    scope: &TenantScope,
    max_file_size: u64,
) -> AppResult<FileInfo> {
    if (data.len() as u64) > max_file_size {
        return Err(AppError::file_too_large(format!(
            "file too large: {} > {} bytes",
            data.len(),
            max_file_size
        )));
    }

    // tenant_id 只来自已验证的 TenantScope（fail-closed）：
    // - Single(tid) → 使用网关验签后的 tid claim；
    // - CrossTenant → 上传必须有明确目标租户，当前接口不提供该通道，显式拒绝
    //   （参照 notification-service create 的同一裁决；跨租户写入将来走
    //   独立授权端点 + 显式 tenant_id 参数）。
    // 客户端 metadata 里的 tenant_id 字段从来不被信任（仅 SDK 兼容字段）。
    let tenant_id = match scope {
        TenantScope::Single(tid) => *tid,
        TenantScope::CrossTenant => {
            return Err(AppError::tenant_scope_required(
                "upload requires a single-tenant scope; cross-tenant upload is rejected",
            ));
        }
    };

    let is_temporary = meta.is_temporary.unwrap_or(false);
    let now = chrono::Utc::now();
    let expires_at = if is_temporary {
        let ttl = meta
            .expires_in_seconds
            .unwrap_or(DEFAULT_TEMPORARY_TTL_SECONDS);
        if ttl <= 0 {
            return Err(AppError::bad_request(
                "FILE_UPLOAD_2003",
                "temporary file TTL must be positive",
            ));
        }
        Some(now + chrono::Duration::seconds(ttl))
    } else {
        None
    };

    let id = Uuid::new_v4().to_string();
    // Object keys are server-generated and never contain client-controlled filename bytes.
    let storage_path = id.clone();
    let data_len = data.len();
    // SHA-256 over the uploaded bytes (not filename/path/client-supplied
    // hash). Single pass over the in-memory buffer — the upload path is
    // already fully buffered (`Bytes`), so this does not re-read or
    // double-buffer the content.
    let hash = Sha256::digest(&data);
    let hash = format!("{hash:x}");
    let info = FileInfo {
        url: String::new(),
        id: id.clone(),
        filename: meta.filename,
        content_type: meta.content_type,
        size: data_len as i64,
        hash: Some(hash),
        storage_path: storage_path.clone(),
        tenant_id,
        user_id: meta.user_id,
        is_temporary,
        expires_at,
        created_at: now,
        updated_at: now,
    };

    storage.put(&storage_path, data).await?;
    if let Err(db_error) = store.save_file_info(&info).await {
        // Compensate object write if metadata persistence fails. A failed
        // compensation is logged for the periodic orphan reconciliation work.
        if let Err(cleanup_error) = storage.delete(&storage_path).await {
            tracing::error!(
                file_id = %id,
                error = %cleanup_error,
                "failed to compensate object after metadata insert failure"
            );
        }
        return Err(db_error.into());
    }

    Ok(info)
}

/// Execute the delete business flow against any `FileMetadataStore`:
/// object deletion precedes metadata deletion; presign metadata rows
/// (foreign key to `file_files`) are removed first. If DB deletion fails,
/// a retry can safely repeat the idempotent object delete and then remove
/// the row.
// check-tenant-scope: delegated (scope enforced by get_file_info / delete_file_info)
pub async fn delete_file_with_store<S: FileMetadataStore + ?Sized>(
    store: &S,
    storage: &dyn ObjectStore,
    id: &str,
    scope: &TenantScope,
) -> AppResult<()> {
    let info = get_file_info_with_store(store, id, scope).await?;
    store.delete_presign_urls_for_file(id).await?;
    storage.delete(&info.storage_path).await?;
    store.delete_file_info(id, scope).await?;
    Ok(())
}

/// Execute the presign-URL business flow against any `FileMetadataStore`:
/// TTL validation/clamping against the file's own expiry, native presigned
/// URL generation by the storage backend, and audit-row persistence.
// check-tenant-scope: delegated (scope enforced by get_file_info)
pub async fn create_presign_url_with_store<S: FileMetadataStore + ?Sized>(
    store: &S,
    storage: &dyn ObjectStore,
    req: CreatePresignUrl,
    scope: &TenantScope,
) -> AppResult<PresignUrlResponse> {
    let info = get_file_info_with_store(store, &req.file_id, scope).await?;
    let expires_in = req.expires_in_seconds.unwrap_or(3600);
    if !(1..=MAX_PRESIGN_TTL_SECONDS).contains(&expires_in) {
        return Err(AppError::bad_request(
            "FILE_PRESIGN_3002",
            format!("presign TTL must be between 1 and {MAX_PRESIGN_TTL_SECONDS} seconds"),
        ));
    }
    let now = chrono::Utc::now();
    let expires_in = info
        .expires_at
        .map(|file_expires_at| expires_in.min((file_expires_at - now).num_seconds()))
        .unwrap_or(expires_in);
    if expires_in <= 0 {
        return Err(AppError::file_not_found("File expired"));
    }
    let expires_at = now + chrono::Duration::seconds(expires_in);

    let url = match req.operation {
        PresignOperation::Put => {
            storage
                .presign_put(&info.storage_path, expires_in as u64)
                .await?
        }
        PresignOperation::Get => {
            storage
                .presign_get(&info.storage_path, expires_in as u64)
                .await?
        }
    }
    .ok_or_else(|| {
        AppError::internal(
            "FILE_PRESIGN_3003",
            "configured storage backend does not support native presigned URLs",
        )
    })?;

    let operation = req.operation;
    let presign = PresignUrl {
        id: Uuid::new_v4().to_string(),
        file_id: req.file_id.clone(),
        operation: operation.as_str().to_string(),
        url: url.clone(),
        expires_at,
        created_by: None,
        created_at: chrono::Utc::now(),
    };
    store.save_presign_url(&presign).await?;

    Ok(PresignUrlResponse {
        url,
        expires_at,
        operation,
    })
}

/// Execute the expired-file cleanup business flow against any
/// `FileMetadataStore` in bounded batches. Failed object deletes retain
/// their metadata row and are retried next cycle.
// check-tenant-scope: internal system maintenance intentionally spans tenants
// (find_expired_temporary_files / delete_file_metadata_by_id are the bare,
// scope-less store methods).
pub async fn cleanup_expired_with_store<S: FileMetadataStore + ?Sized>(
    store: &S,
    storage: &dyn ObjectStore,
    limit: i64,
) -> AppResult<usize> {
    let now = chrono::Utc::now();
    // Expired capabilities are no longer usable; remove them to avoid
    // retaining stale bearer URLs and to release file metadata references.
    store.delete_expired_presign_urls(now).await?;
    let expired = store.find_expired_temporary_files(now, limit).await?;

    let mut removed = 0usize;
    for info in expired {
        store.delete_presign_urls_for_file(&info.id).await?;
        if let Err(error) = storage.delete(&info.storage_path).await {
            tracing::warn!(file_id = %info.id, error = %error, "expired file object deletion failed; will retry");
            continue;
        }
        // If this fails, the next cycle retries the idempotent object delete
        // and then attempts metadata removal again.
        store.delete_file_metadata_by_id(&info.id).await?;
        removed += 1;
    }
    Ok(removed)
}

/// S3 SigV4 query authentication supports at most seven days.
const MAX_PRESIGN_TTL_SECONDS: i64 = 7 * 24 * 60 * 60;
const DEFAULT_TEMPORARY_TTL_SECONDS: i64 = 24 * 60 * 60;

#[derive(Clone)]
pub struct FileService {
    pool: DbPool,
    metadata_store: Arc<dyn FileMetadataStore>,
    storage: Arc<dyn ObjectStore>,
    max_file_size: u64,
    /// JWKS cache used by the service-JWT audience middleware.
    pub jwks: Arc<idevance_common_jwt::JWKSCache>,
}

impl FileService {
    pub fn new(
        pool: DbPool,
        storage: Arc<dyn ObjectStore>,
        base_url: String,
        max_file_size: u64,
        jwks: Arc<idevance_common_jwt::JWKSCache>,
    ) -> Self {
        let metadata_store: Arc<dyn FileMetadataStore> =
            Arc::new(SqlFileMetadataStore::new(pool.clone()));
        Self::with_store(pool, metadata_store, storage, base_url, max_file_size, jwks)
    }

    /// Assemble the service around an injected metadata store. Production
    /// wiring goes through [`Self::new`] (SQL store); tests pass the in-memory
    /// implementation to exercise the HTTP layer without a database. SQL
    /// fidelity is owned by the store contract suite, not by the HTTP tests.
    pub fn with_store(
        pool: DbPool,
        metadata_store: Arc<dyn FileMetadataStore>,
        storage: Arc<dyn ObjectStore>,
        _base_url: String,
        max_file_size: u64,
        jwks: Arc<idevance_common_jwt::JWKSCache>,
    ) -> Self {
        Self {
            pool,
            metadata_store,
            storage,
            max_file_size,
            jwks,
        }
    }

    pub fn pool_ref(&self) -> &DbPool {
        &self.pool
    }

    // check-tenant-scope: delegated (upload_with_store resolves tenant_id from the verified TenantScope)
    pub async fn upload(
        &self,
        data: Bytes,
        meta: UploadFileMeta,
        scope: &TenantScope,
    ) -> AppResult<FileInfo> {
        upload_with_store(
            self.metadata_store.as_ref(),
            self.storage.as_ref(),
            data,
            meta,
            scope,
            self.max_file_size,
        )
        .await
    }

    // check-tenant-scope: delegated (and_tenant applied inside get_file_info)
    pub async fn download(&self, id: &str, scope: &TenantScope) -> AppResult<Bytes> {
        let info = self.get_file_info(id, scope).await?;
        if let Some(expires_at) = info.expires_at {
            if expires_at <= chrono::Utc::now() {
                return Err(AppError::file_not_found("File expired"));
            }
        }
        self.storage.get(&info.storage_path).await
    }

    // Object deletion precedes metadata deletion. If DB deletion fails, a retry
    // can safely repeat the idempotent object delete and then remove the row.
    // check-tenant-scope: delegated (and_tenant applied inside get_file_info/delete_file_info)
    pub async fn delete(&self, id: &str, scope: &TenantScope) -> AppResult<()> {
        delete_file_with_store(
            self.metadata_store.as_ref(),
            self.storage.as_ref(),
            id,
            scope,
        )
        .await
    }

    // check-tenant-scope: delegated (scope enforced by get_file_info)
    pub async fn create_presign_url(
        &self,
        req: CreatePresignUrl,
        scope: &TenantScope,
    ) -> AppResult<PresignUrlResponse> {
        create_presign_url_with_store(
            self.metadata_store.as_ref(),
            self.storage.as_ref(),
            req,
            scope,
        )
        .await
    }

    // check-tenant-scope: delegated (scope enforced by normalize_file_query and FileMetadataStore::query_files)
    pub async fn query_files(
        &self,
        query: QueryFiles,
        scope: &TenantScope,
    ) -> AppResult<PagedFiles> {
        query_files_with_store(self.metadata_store.as_ref(), query, scope).await
    }

    // check-tenant-scope: delegated (and_tenant applied inside FileMetadataStore::get_file_info)
    pub async fn get_file_info(&self, id: &str, scope: &TenantScope) -> AppResult<FileInfo> {
        get_file_info_with_store(self.metadata_store.as_ref(), id, scope).await
    }

    /// Delete expired temporary objects in bounded batches.
    // check-tenant-scope: internal system maintenance intentionally spans tenants.
    /// Failed object deletes retain their metadata row and are retried next cycle.
    pub async fn cleanup_expired(&self, limit: i64) -> AppResult<usize> {
        cleanup_expired_with_store(self.metadata_store.as_ref(), self.storage.as_ref(), limit).await
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_file_query;
    use crate::models::file_info::QueryFiles;
    use idevance_jwt_ctx::TenantScope;

    fn empty_query() -> QueryFiles {
        QueryFiles {
            tenant_id: None,
            user_id: None,
            filename: None,
            page: None,
            size: None,
        }
    }

    #[test]
    fn normalize_defaults_and_clamping() {
        let norm = normalize_file_query(&empty_query(), &TenantScope::Single(1))
            .expect("default query should normalize");
        assert_eq!(norm.page, 1);
        assert_eq!(norm.size, 20);
        assert_eq!(norm.filter.limit, 20);
        assert_eq!(norm.filter.offset, 0);
        assert_eq!(norm.filter.narrow_tenant_id, None);
        assert_eq!(norm.filter.user_id, None);
        assert_eq!(norm.filter.filename_contains, None);

        let zero_bounds = QueryFiles {
            page: Some(0),
            size: Some(0),
            ..empty_query()
        };
        let norm = normalize_file_query(&zero_bounds, &TenantScope::Single(1)).unwrap();
        assert_eq!((norm.page, norm.size), (1, 1));
        assert_eq!((norm.filter.limit, norm.filter.offset), (1, 0));

        let upper_bound = QueryFiles {
            page: Some(3),
            size: Some(500),
            ..empty_query()
        };
        let norm = normalize_file_query(&upper_bound, &TenantScope::Single(1)).unwrap();
        assert_eq!((norm.page, norm.size), (3, 100));
        assert_eq!((norm.filter.limit, norm.filter.offset), (100, 200));
    }

    #[test]
    fn normalize_wide_integer_offset_prevents_overflow() {
        let extreme = QueryFiles {
            page: Some(u32::MAX),
            size: Some(100),
            ..empty_query()
        };
        let norm = normalize_file_query(&extreme, &TenantScope::Single(1)).unwrap();
        assert_eq!(norm.page, u32::MAX);
        assert_eq!(norm.size, 100);
        let expected_offset = (u64::from(u32::MAX) - 1) * 100;
        assert_eq!(norm.filter.offset, expected_offset as i64);
        assert!(norm.filter.offset > 0);
    }

    #[test]
    fn normalize_empty_string_filters_become_none() {
        let query = QueryFiles {
            tenant_id: None,
            user_id: Some(String::new()),
            filename: Some(String::new()),
            page: Some(1),
            size: Some(20),
        };
        let norm = normalize_file_query(&query, &TenantScope::Single(1)).unwrap();
        assert_eq!(norm.filter.user_id, None);
        assert_eq!(norm.filter.filename_contains, None);
    }

    #[test]
    fn normalize_single_scope_ignores_client_tenant_id() {
        for raw in ["2", "-1", "abc", ""] {
            let query = QueryFiles {
                tenant_id: Some(raw.to_string()),
                ..empty_query()
            };
            let norm = normalize_file_query(&query, &TenantScope::Single(1))
                .expect("Single scope must ignore client tenant_id");
            assert_eq!(norm.filter.narrow_tenant_id, None);
        }
    }

    #[test]
    fn normalize_cross_tenant_valid_and_invalid_tenant_id() {
        // Omitted tenant_id -> no narrowing
        let norm = normalize_file_query(&empty_query(), &TenantScope::CrossTenant).unwrap();
        assert_eq!(norm.filter.narrow_tenant_id, None);

        // Non-negative integers (including 0) -> accepted as narrowing filter
        for (raw, expected) in [("0", 0i64), ("2", 2i64), ("9223372036854775807", i64::MAX)] {
            let query = QueryFiles {
                tenant_id: Some(raw.to_string()),
                ..empty_query()
            };
            let norm = normalize_file_query(&query, &TenantScope::CrossTenant).unwrap();
            assert_eq!(norm.filter.narrow_tenant_id, Some(expected));
        }

        // Invalid, negative, empty, or overflowing tenant_id -> FILE_QUERY_2005
        for invalid in ["abc", "-1", "", " 2", "99999999999999999999999"] {
            let query = QueryFiles {
                tenant_id: Some(invalid.to_string()),
                ..empty_query()
            };
            let err = normalize_file_query(&query, &TenantScope::CrossTenant)
                .expect_err(&format!("invalid tenant_id `{invalid}` must be rejected"));
            assert_eq!(err.code(), "FILE_QUERY_2005");
        }
    }
}
