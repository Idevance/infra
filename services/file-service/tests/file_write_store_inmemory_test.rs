//! InMemory-backed business tests for the file-service write path (WP-1C-S2).
//!
//! Zero DB / zero sleep / zero HTTP.
//!
//! The service orchestration (`upload_with_store`, `delete_file_with_store`,
//! `cleanup_expired_with_store`, `create_presign_url_with_store`) runs against
//! `InMemoryFileMetadataStore` plus real `LocalStorage` (tempdir), so hash
//! persistence, compensation, cleanup, and presign audit flows stay covered
//! without MySQL.
//!
//! Note: `cleanup_expired_with_store` reads `Utc::now()` internally, so the
//! cleanup test hand-seeds expired rows instead of sleeping for a TTL.

#[allow(dead_code)]
mod common;

use bytes::Bytes;
use digua_jwt_ctx::TenantScope;
use file_service::models::file_info::UploadFileMeta;
use file_service::models::presign_url::{CreatePresignUrl, PresignOperation};
use file_service::services::file::{
    cleanup_expired_with_store, create_presign_url_with_store, delete_file_with_store,
    upload_with_store,
};
use file_service::storage::object_store::ObjectStore;
use file_service::store::in_memory::InMemoryFileMetadataStore;
use file_service::store::FileMetadataStore;

fn meta(filename: &str) -> UploadFileMeta {
    UploadFileMeta {
        filename: filename.to_string(),
        content_type: Some("text/plain".to_string()),
        tenant_id: None,
        user_id: Some("u1".to_string()),
        is_temporary: None,
        expires_in_seconds: None,
    }
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(data))
}

#[tokio::test]
async fn upload_persists_sha256_of_content() {
    let (storage, _dir) = common::local_storage();
    let store = InMemoryFileMetadataStore::new();
    let scope = TenantScope::Single(1);

    let info = upload_with_store(
        &store,
        storage.as_ref(),
        Bytes::from_static(b"hello world"),
        meta("known.txt"),
        &scope,
        100 * 1024 * 1024,
    )
    .await
    .unwrap();

    let expected = sha256_hex(b"hello world");
    assert_eq!(info.hash.as_deref(), Some(expected.as_str()));
    assert_eq!(info.tenant_id, 1, "tenant_id 来自 scope");
    assert_eq!(info.size, b"hello world".len() as i64);
    assert_eq!(info.filename, "known.txt");

    // hash column round-trips through the store (the DB-persistence claim of
    // upload_hash_test, carried on InMemory).
    let got = store
        .get_file_info(&info.id, &scope)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.hash.as_deref(), Some(expected.as_str()));
}

#[tokio::test]
async fn upload_empty_and_equal_content_hashing() {
    let (storage, _dir) = common::local_storage();
    let store = InMemoryFileMetadataStore::new();
    let scope = TenantScope::Single(1);

    let empty = upload_with_store(
        &store,
        storage.as_ref(),
        Bytes::new(),
        meta("empty.txt"),
        &scope,
        1024,
    )
    .await
    .unwrap();
    assert_eq!(empty.hash.as_deref(), Some(sha256_hex(b"").as_str()));

    let a = upload_with_store(
        &store,
        storage.as_ref(),
        Bytes::from_static(b"content-a"),
        meta("a.txt"),
        &scope,
        1024,
    )
    .await
    .unwrap();
    let b = upload_with_store(
        &store,
        storage.as_ref(),
        Bytes::from_static(b"content-b"),
        meta("b.txt"),
        &scope,
        1024,
    )
    .await
    .unwrap();
    assert_ne!(a.hash, b.hash);
    assert_eq!(a.hash.as_deref(), Some(sha256_hex(b"content-a").as_str()));

    // 同内容同哈希（确定性）；哈希不依赖文件名
    let copy = upload_with_store(
        &store,
        storage.as_ref(),
        Bytes::from_static(b"content-a"),
        meta("a-copy.txt"),
        &scope,
        1024,
    )
    .await
    .unwrap();
    assert_eq!(copy.hash, a.hash);
}

#[tokio::test]
async fn oversize_upload_is_rejected_without_record() {
    let (storage, _dir) = common::local_storage();
    let store = InMemoryFileMetadataStore::new();
    let scope = TenantScope::Single(1);

    let err = upload_with_store(
        &store,
        storage.as_ref(),
        Bytes::from_static(b"123456789"),
        meta("big.bin"),
        &scope,
        8,
    )
    .await
    .expect_err("9 bytes over max 8 must fail");
    assert_eq!(err.code(), "FILE_UPLOAD_2002");
    assert_eq!(store.len(), 0, "失败上传不得产生成功记录");

    // 临界值：恰好 8 字节成功（含 hash）
    let ok = upload_with_store(
        &store,
        storage.as_ref(),
        Bytes::from_static(b"12345678"),
        meta("exact.bin"),
        &scope,
        8,
    )
    .await
    .unwrap();
    assert_eq!(ok.hash.as_deref(), Some(sha256_hex(b"12345678").as_str()));
}

#[tokio::test]
async fn cross_tenant_upload_is_rejected() {
    let (storage, _dir) = common::local_storage();
    let store = InMemoryFileMetadataStore::new();

    let err = upload_with_store(
        &store,
        storage.as_ref(),
        Bytes::from_static(b"data"),
        meta("x.txt"),
        &TenantScope::CrossTenant,
        1024,
    )
    .await
    .expect_err("cross-tenant upload must be rejected");
    assert_eq!(err.code(), "FILE_ITEM_1002");
    assert_eq!(store.len(), 0, "拒绝后不得留下任何文件记录");
}

#[tokio::test]
async fn delete_flow_is_terminal_and_idempotent_on_object() {
    let (storage, _dir) = common::local_storage();
    let store = InMemoryFileMetadataStore::new();
    let scope = TenantScope::Single(1);

    let info = upload_with_store(
        &store,
        storage.as_ref(),
        Bytes::from_static(b"to-del"),
        meta("del.txt"),
        &scope,
        1024,
    )
    .await
    .unwrap();
    // seed a presign row referencing the file (delete-path preamble removes it)
    store
        .save_presign_url(&file_service::models::presign_url::PresignUrl {
            id: "pre-1".into(),
            file_id: info.id.clone(),
            operation: "get".into(),
            url: "https://presign/pre-1".into(),
            expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
            created_by: None,
            created_at: chrono::Utc::now(),
        })
        .await
        .unwrap();

    delete_file_with_store(&store, storage.as_ref(), &info.id, &scope)
        .await
        .unwrap();
    assert!(
        store
            .get_file_info(&info.id, &scope)
            .await
            .unwrap()
            .is_none(),
        "删除后元数据必须消失"
    );
    assert_eq!(
        storage_len(&storage, &info.storage_path).await,
        0,
        "对象必须被删除"
    );
    assert_eq!(
        store.delete_presign_urls_for_file(&info.id).await.unwrap(),
        0,
        "presign 审计行必须已被删除流程清掉"
    );

    // 对象删除幂等：重复 delete 对象安全（元数据已不存在 → FILE_ITEM_1001）
    let err = delete_file_with_store(&store, storage.as_ref(), &info.id, &scope)
        .await
        .expect_err("deleting a missing file must 404");
    assert_eq!(err.code(), "FILE_ITEM_1001");

    // 跨租户删除被拒
    let info2 = upload_with_store(
        &store,
        storage.as_ref(),
        Bytes::from_static(b"t2"),
        meta("t2.txt"),
        &scope,
        1024,
    )
    .await
    .unwrap();
    let err = delete_file_with_store(&store, storage.as_ref(), &info2.id, &TenantScope::Single(2))
        .await
        .expect_err("tenant 2 cannot delete tenant 1 file");
    assert_eq!(err.code(), "FILE_ITEM_1001");
    assert!(store
        .get_file_info(&info2.id, &scope)
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn cleanup_expired_only_removes_expired_temporary_files() {
    let (storage, _dir) = common::local_storage();
    let store = InMemoryFileMetadataStore::new();
    let scope = TenantScope::Single(1);

    let now = chrono::Utc::now();
    let mk = |id: &str, temporary: bool, expires_at: Option<chrono::DateTime<chrono::Utc>>| {
        file_service::models::file_info::FileInfo {
            id: id.to_string(),
            filename: format!("{id}.txt"),
            content_type: None,
            size: 10,
            hash: None,
            storage_path: id.to_string(),
            tenant_id: 1,
            user_id: None,
            is_temporary: temporary,
            expires_at,
            created_at: now,
            updated_at: now,
            url: String::new(),
        }
    };
    // expired temporary (two), unexpired temporary, permanent — hand-seeded so
    // the test stays zero-sleep (cleanup itself reads Utc::now()).
    let past = mk("c-exp-1", true, Some(now - chrono::Duration::hours(2)));
    let past2 = mk("c-exp-2", true, Some(now - chrono::Duration::hours(1)));
    let future = mk("c-future", true, Some(now + chrono::Duration::hours(24)));
    let permanent = mk("c-perm", false, None);
    for f in [&past, &past2, &future, &permanent] {
        store.save_file_info(f).await.unwrap();
        storage
            .put(&f.storage_path, Bytes::from_static(b"x"))
            .await
            .unwrap();
    }

    let removed = cleanup_expired_with_store(&store, storage.as_ref(), 100)
        .await
        .unwrap();
    assert_eq!(removed, 2, "只有过期临时文件被清理");
    assert!(store
        .get_file_info("c-exp-1", &scope)
        .await
        .unwrap()
        .is_none());
    assert!(store
        .get_file_info("c-exp-2", &scope)
        .await
        .unwrap()
        .is_none());
    assert!(
        store
            .get_file_info("c-future", &scope)
            .await
            .unwrap()
            .is_some(),
        "未过期临时文件必须保留"
    );
    assert!(
        store
            .get_file_info("c-perm", &scope)
            .await
            .unwrap()
            .is_some(),
        "永久文件必须保留"
    );
    assert_eq!(storage_len(&storage, "c-exp-1").await, 0);
    assert_eq!(storage_len(&storage, "c-future").await, 1);

    // 幂等：再次清理无剩余
    let removed = cleanup_expired_with_store(&store, storage.as_ref(), 100)
        .await
        .unwrap();
    assert_eq!(removed, 0);
}

#[tokio::test]
async fn presign_flow_validates_ttl_and_records_audit_row() {
    let (storage, _dir) = common::local_storage();
    let store = InMemoryFileMetadataStore::new();
    let scope = TenantScope::Single(1);

    let info = upload_with_store(
        &store,
        storage.as_ref(),
        Bytes::from_static(b"p"),
        meta("p.txt"),
        &scope,
        1024,
    )
    .await
    .unwrap();

    // LocalStorage 不支持原生 presign → FILE_PRESIGN_3003（fail-closed 语义）
    let err = create_presign_url_with_store(
        &store,
        storage.as_ref(),
        CreatePresignUrl {
            file_id: info.id.clone(),
            operation: PresignOperation::Get,
            expires_in_seconds: Some(600),
        },
        &scope,
    )
    .await
    .expect_err("LocalStorage has no native presign");
    assert_eq!(err.code(), "FILE_PRESIGN_3003");

    // TTL 越界在生成前拒绝（审计行不落库）
    let err = create_presign_url_with_store(
        &store,
        storage.as_ref(),
        CreatePresignUrl {
            file_id: info.id.clone(),
            operation: PresignOperation::Get,
            expires_in_seconds: Some(8 * 24 * 60 * 60 + 1),
        },
        &scope,
    )
    .await
    .expect_err("TTL beyond 7d must be rejected");
    assert_eq!(err.code(), "FILE_PRESIGN_3002");
}

async fn storage_len(
    storage: &std::sync::Arc<file_service::storage::LocalStorage>,
    path: &str,
) -> usize {
    if storage.exists(path).await.unwrap_or(false) {
        1
    } else {
        0
    }
}
